//! XML POST password authentication for the AnyConnect SSL VPN.
use crate::protocol::invalid;
use roxmltree::{Document, Node, ParsingOptions};
use std::io;
use url::Url;
use zeroize::Zeroizing;

const CLIENT_VERSION: &str = "<version who=\"vpn\">4.10</version>";

/// Password login for a single connection attempt.
pub struct Login<'a> {
    username: &'a str,
    password: &'a str,
    device_id: Option<[u8; 16]>,
    sent_password: bool,
}

pub(crate) enum Reply {
    Form {
        action: Url,
        body: Zeroizing<String>,
    },
    Complete {
        token: Option<Zeroizing<String>>,
    },
}

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "VPN gateway requires an unsupported authentication form",
    )
}

fn escape(text: &str, output: &mut String) -> io::Result<()> {
    for ch in text.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '\t' | '\n' | '\r' => output.push(ch),
            ch if ch < ' ' || matches!(ch, '\u{fffe}' | '\u{ffff}') => {
                return Err(invalid("invalid XML text in VPN authentication"));
            }
            ch => output.push(ch),
        }
    }
    Ok(())
}

fn child<'a, 'i>(node: Node<'a, 'i>, tag: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.has_tag_name(tag))
}

fn element(output: &mut String, tag: &str, value: &str) -> io::Result<()> {
    // Field names in the reply become XML element names.
    if !tag.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || !tag
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
    {
        return Err(invalid("invalid VPN form field name"));
    }
    output.push('<');
    output.push_str(tag);
    output.push('>');
    escape(value, output)?;
    output.push_str("</");
    output.push_str(tag);
    output.push('>');
    Ok(())
}

pub(crate) fn same_gateway(base: &Url, endpoint: &str) -> io::Result<Url> {
    let url = base
        .join(endpoint)
        .map_err(|_| invalid("invalid VPN authentication endpoint"))?;
    if url.origin() != base.origin()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "VPN authentication endpoint changed origin or specified credentials or a fragment",
        ));
    }
    Ok(url)
}

impl<'a> Login<'a> {
    /// Create a login without a persistent device identifier.
    pub fn new(username: &'a str, password: &'a str) -> Self {
        Self {
            username,
            password,
            device_id: None,
            sent_password: false,
        }
    }

    /// Send a stable, caller-provided `unique-id-global` in the XML login.
    /// Use a different opaque identifier for each gateway to avoid linking devices across sites.
    #[must_use]
    pub fn with_device_id(mut self, id: [u8; 16]) -> Self {
        self.device_id = Some(id);
        self
    }

    fn envelope(&self, typ: &str) -> Zeroizing<String> {
        let platform = if cfg!(windows) { "win" } else { "linux-64" };
        let attr = self.device_id.map_or_else(String::new, |id| {
            format!(" unique-id-global=\"{:032x}\"", u128::from_be_bytes(id))
        });
        Zeroizing::new(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><config-auth client=\"vpn\" type=\"{typ}\">{CLIENT_VERSION}<device-id{attr}>{platform}</device-id>"
        ))
    }

    pub(crate) fn init(&self, gateway: &Url) -> io::Result<Zeroizing<String>> {
        let mut body = self.envelope("init");
        body.push_str("<group-access>");
        escape(gateway.as_str(), &mut body)?;
        body.push_str("</group-access></config-auth>");
        Ok(body)
    }

    pub(crate) fn respond(&mut self, xml: &str, current: &Url) -> io::Result<Reply> {
        // Cisco commonly includes an external DOCTYPE declaration. Never resolve
        // its system identifier or accept general entity declarations.
        if xml.contains("<!ENTITY") {
            return Err(invalid("entity declaration in VPN authentication form"));
        }
        let doc = Document::parse_with_options(
            xml,
            ParsingOptions {
                allow_dtd: true,
                nodes_limit: 4096,
                ..Default::default()
            },
        )
        .map_err(|_| invalid("invalid VPN authentication XML"))?;
        let root = doc.root_element();
        if !root.has_tag_name("config-auth") {
            return Err(unsupported());
        }
        if root.descendants().any(|node| {
            node.has_tag_name("dynamic-split-include-domains")
                || node.has_tag_name("dynamic-split-exclude-domains")
        }) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "VPN gateway requires domain-based dynamic split routing",
            ));
        }
        if child(root, "host-scan").is_some() || child(root, "client-cert-request").is_some() {
            return Err(unsupported());
        }
        match root.attribute("type") {
            Some("complete") => {
                return Ok(Reply::Complete {
                    token: child(root, "session-token")
                        .and_then(|v| v.text())
                        .map(|s| Zeroizing::new(s.to_owned())),
                });
            }
            Some("auth-request") => {}
            _ => return Err(unsupported()),
        }
        let auth = child(root, "auth").ok_or_else(unsupported)?;
        if auth.attribute("id") == Some("challenge") {
            return Err(unsupported());
        }
        let form = child(auth, "form").ok_or_else(unsupported)?;
        if !form
            .attribute("method")
            .unwrap_or("post")
            .eq_ignore_ascii_case("post")
        {
            return Err(unsupported());
        }
        let action = same_gateway(current, form.attribute("action").unwrap_or(""))?;
        let mut body = self.envelope("auth-reply");
        if let Some(opaque) = child(root, "opaque") {
            body.push_str(&xml[opaque.range()]);
        }
        let group = selected_group(form)?;
        body.push_str("<auth>");
        for field in form.children().filter(Node::is_element) {
            if field.has_tag_name("select") && field.attribute("name") == Some("group_list") {
                continue;
            }
            if !field.has_tag_name("input") {
                return Err(unsupported());
            }
            let ty = field.attribute("type").unwrap_or("text");
            if ty == "submit"
                || (group.is_some()
                    && field.attribute("second-auth") == Some("1")
                    && matches!(ty, "text" | "password"))
            {
                continue;
            }
            let name = field.attribute("name").ok_or_else(unsupported)?;
            let value = match (name, ty) {
                ("username", "text") => self.username,
                ("password", "password") if !self.sent_password => {
                    self.sent_password = true;
                    self.password
                }
                (_, "hidden") => field.attribute("value").unwrap_or(""),
                _ => return Err(unsupported()),
            };
            element(&mut body, name, value)?;
        }
        body.push_str("</auth>");
        if let Some(group) = group {
            element(&mut body, "group-select", group)?;
        }
        body.push_str("</config-auth>");
        Ok(Reply::Form { action, body })
    }
}

fn selected_group<'a>(form: Node<'a, '_>) -> io::Result<Option<&'a str>> {
    let Some(list) = form
        .children()
        .find(|n| n.has_tag_name("select") && n.attribute("name") == Some("group_list"))
    else {
        return Ok(None);
    };
    let mut options = list.children().filter(|n| n.has_tag_name("option"));
    let first = options.next().ok_or_else(unsupported)?;
    let selected = if options.clone().next().is_none() {
        first
    } else {
        std::iter::once(first)
            .chain(options)
            .find(|n| matches!(n.attribute("selected"), Some("true" | "selected" | "1")))
            .ok_or_else(unsupported)?
    };
    if selected.attribute("second-auth") == Some("1") || selected.attribute("noaaa") == Some("1") {
        return Err(unsupported());
    }
    selected
        .attribute("value")
        .or_else(|| selected.text())
        .map(Some)
        .ok_or_else(unsupported)
}
