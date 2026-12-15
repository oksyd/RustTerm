//! The Easy Print driver exposes a portable document queue, never a system DEVMODE.

use roxmltree::{Document as Xml, ParsingOptions};
use std::{
    fs::File,
    io::{Read, Seek},
};

pub(super) struct Document;

// Driver-independent DEVMODEW. Do not include the client queue name or
// driver-private extension. The system spooler scales the rendered document.
const FIELDS: u32 = 1 | 2 | 0x100 | 0x400 | 0x800;
const SIZE: u32 = 220;
const PAPERS: [(u16, &str, &str, i32, i32); 4] = [
    (9, "ISOA4", "A4", 2100, 2970),
    (1, "NorthAmericaLetter", "Letter", 2159, 2794),
    (5, "NorthAmericaLegal", "Legal", 2159, 3556),
    (11, "ISOA5", "A5", 1480, 2100),
];
const PSF: &str = "http://schemas.microsoft.com/windows/2003/08/printing/printschemaframework";
const PSK: &str = "http://schemas.microsoft.com/windows/2003/08/printing/printschemakeywords";

#[derive(Default)]
struct Settings {
    paper: usize,
    landscape: bool,
    mono: bool,
}

fn parse(text: &str) -> Option<Xml<'_>> {
    Xml::parse_with_options(
        text,
        ParsingOptions {
            nodes_limit: 16_384,
            ..Default::default()
        },
    )
    .ok()
}

fn field(input: &[u8], n: usize) -> Option<u16> {
    Some(u16::from_le_bytes(input.get(n..n + 2)?.try_into().ok()?))
}

fn keyword<'a>(node: roxmltree::Node<'a, '_>) -> Option<&'a str> {
    let (prefix, name) = node.attribute("name")?.split_once(':')?;
    (node.lookup_namespace_uri(Some(prefix)) == Some(PSK)).then_some(name)
}

impl Settings {
    fn load(input: &[u8], ticket: &[u8]) -> Option<Self> {
        let mut s = Self::default();
        if !input.is_empty() {
            let length = usize::from(field(input, 68)?);
            if length < 92 || length + usize::from(field(input, 70)?) != input.len() {
                return None;
            }
            let flags = u32::from_le_bytes(input.get(72..76)?.try_into().ok()?);
            if flags & 1 != 0 {
                s.landscape = field(input, 76)? == 2;
            }
            if flags & 2 != 0 {
                let id = field(input, 78)?;
                s.paper = PAPERS.iter().position(|p| p.0 == id).unwrap_or_default();
            }
            if flags & 0x800 != 0 {
                s.mono = field(input, 92)? == 1;
            }
        }
        if ticket.is_empty() {
            return Some(s);
        }
        let text = std::str::from_utf8(ticket).ok()?.trim_end_matches('\0');
        let doc = parse(text)?;
        let root = doc.root_element();
        if !root.has_tag_name((PSF, "PrintTicket")) {
            return None;
        }
        for feature in root.children().filter(|n| n.has_tag_name((PSF, "Feature"))) {
            let Some(option) = feature
                .children()
                .find(|n| n.has_tag_name((PSF, "Option")))
                .and_then(keyword)
            else {
                continue;
            };
            match keyword(feature) {
                Some("PageMediaSize") => {
                    s.paper = PAPERS
                        .iter()
                        .position(|p| p.1 == option)
                        .unwrap_or_default()
                }
                Some("PageOrientation") => s.landscape = option == "Landscape",
                Some("PageOutputColor") => s.mono = matches!(option, "Monochrome" | "Grayscale"),
                _ => {}
            }
        }
        Some(s)
    }

    fn xml(&self, caps: bool) -> Vec<u8> {
        let tag = if caps {
            "PrintCapabilities"
        } else {
            "PrintTicket"
        };
        let mut xml = format!(
            r#"<psf:{tag} xmlns:psf="{PSF}" xmlns:psk="{PSK}" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xsd="http://www.w3.org/2001/XMLSchema" version="1">"#
        );
        for (name, values, selected) in [
            ("PageMediaSize", &PAPERS.map(|p| p.1)[..], self.paper),
            (
                "PageOrientation",
                &["Portrait", "Landscape"][..],
                usize::from(self.landscape),
            ),
            (
                "PageOutputColor",
                &["Color", "Monochrome"][..],
                usize::from(self.mono),
            ),
        ] {
            xml.push_str(&format!(r#"<psf:Feature name="psk:{name}">"#));
            for (i, value) in values.iter().enumerate() {
                if !caps && i != selected {
                    continue;
                }
                xml.push_str(&format!(r#"<psf:Option name="psk:{value}">"#));
                if name == "PageMediaSize" {
                    for (dimension, n) in [("Width", PAPERS[i].3), ("Height", PAPERS[i].4)] {
                        xml.push_str(&format!(r#"<psf:ScoredProperty name="psk:MediaSize{dimension}"><psf:Value xsi:type="xsd:integer">{}</psf:Value></psf:ScoredProperty>"#,n*100));
                    }
                }
                xml.push_str("</psf:Option>");
            }
            xml.push_str("</psf:Feature>");
        }
        xml.push_str(&format!("</psf:{tag}>"));
        xml.into_bytes()
    }
}

fn padded(name: &str, size: usize) -> Vec<u8> {
    name.encode_utf16()
        .chain(std::iter::repeat(0))
        .take(size)
        .flat_map(u16::to_le_bytes)
        .collect()
}

impl rustrdp::xps::Driver for Document {
    fn capability(&self, code: u16) -> Option<(u32, Vec<u8>)> {
        let scalar = |n| Some((n, Vec::new()));
        let array = |data| Some((PAPERS.len() as u32, data));
        match code {
            1 => scalar(FIELDS),
            2 => array(PAPERS.iter().flat_map(|p| p.0.to_le_bytes()).collect()),
            3 => array(
                PAPERS
                    .iter()
                    .flat_map(|p| [p.3, p.4])
                    .flat_map(i32::to_le_bytes)
                    .collect(),
            ),
            4 => scalar((2100 << 16) | 1480),
            5 => scalar((3556 << 16) | 2159),
            6 | 9 | 22 => scalar(0),
            7 => scalar(SIZE),
            8 => scalar(0x401),
            10 | 18 | 32 => scalar(1),
            11 => Some((1, 7u16.to_le_bytes().to_vec())),
            12 => Some((1, padded("Automatic", 24))),
            13 => Some((
                1,
                [300i32, 300]
                    .into_iter()
                    .flat_map(i32::to_le_bytes)
                    .collect(),
            )),
            16 => array(PAPERS.iter().flat_map(|p| padded(p.2, 64)).collect()),
            17 => scalar(90),
            _ => None,
        }
    }
    fn devmode(&self, input: &[u8], ticket: &[u8]) -> Option<Vec<u8>> {
        let s = Settings::load(input, ticket)?;
        let mut data = padded("Remote Desktop", 32);
        data.resize(SIZE as usize, 0);
        for (off, value) in [
            (64, 0x401),
            (66, 1),
            (68, SIZE as u16),
            (76, 1 + u16::from(s.landscape)),
            (78, PAPERS[s.paper].0),
            (86, 1),
            (88, 7),
            (90, 300),
            (92, 2 - u16::from(s.mono)),
            (96, 300),
        ] {
            data[off..off + 2].copy_from_slice(&value.to_le_bytes());
        }
        data[72..76].copy_from_slice(&FIELDS.to_le_bytes());
        Some(data)
    }
    fn ticket(&self, input: &[u8], ticket: &[u8]) -> Option<Vec<u8>> {
        // DEVMODE_TO_PRINT_TKT overrides the base ticket with DEVMODE fields.
        let s = if input.is_empty() {
            Settings::load(input, ticket)?
        } else {
            Settings::load(input, &[])?
        };
        Some(s.xml(false))
    }
    fn capabilities(&self, ticket: &[u8]) -> Option<Vec<u8>> {
        Some(Settings::load(&[], ticket)?.xml(true))
    }
}

pub(super) fn validate(file: &mut File) -> Option<()> {
    file.rewind().ok()?;
    let mut zip = zip::ZipArchive::new(&mut *file).ok()?;
    if zip.len() > 8192 || zip.offset() != 0 {
        return None;
    }
    let mut total = 0u64;
    let mut root = None;
    let mut types = false;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).ok()?;
        entry.enclosed_name()?;
        total = total.checked_add(entry.size())?;
        if total > 512 * 1024 * 1024 || entry.encrypted() || entry.is_symlink() {
            return None;
        }
        let name = std::str::from_utf8(entry.name_raw()).ok()?.to_owned();
        if name == "[Content_Types].xml" {
            types = true;
        }
        if !name.ends_with(".rels") {
            continue;
        }
        if entry.size() > 1024 * 1024 {
            return None;
        }
        let mut text = String::new();
        entry
            .by_ref()
            .take(1024 * 1024 + 1)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() > 1024 * 1024 {
            return None;
        }
        let doc = parse(&text)?;
        for rel in doc.descendants().filter(|n| n.has_tag_name("Relationship")) {
            let target = rel.attribute("Target")?;
            if rel.attribute("TargetMode").is_some_and(|v| v != "Internal")
                || target.contains([':', '\\'])
                || target.starts_with("//")
            {
                return None;
            }
            if name == "_rels/.rels"
                && matches!(
                    rel.attribute("Type"),
                    Some(
                        "http://schemas.microsoft.com/xps/2005/06/fixedrepresentation"
                            | "http://schemas.openxps.org/oxps/v1.0/fixedrepresentation"
                    )
                )
            {
                root = Some(target.trim_start_matches('/').to_owned());
            }
        }
    }
    if !types || !zip.by_name(&root?).ok()?.is_file() {
        return None;
    }
    drop(zip);
    file.rewind().ok()
}

#[cfg(target_os = "linux")]
pub(super) const CONVERTER: &str = "/usr/bin/xpstopdf";
#[cfg(target_os = "linux")]
pub(super) fn to_pdf(input: File) -> Option<File> {
    use std::{os::unix::process::CommandExt, process::Command};
    let mut output = tempfile::tempfile().ok()?;
    let mut command = Command::new(CONVERTER);
    command
        .args(["/proc/self/fd/0", "/proc/self/fd/1"])
        .stdin(input)
        .stdout(output.try_clone().ok()?);
    // SAFETY: setrlimit is async-signal-safe. The limits apply only to the converter.
    unsafe {
        command.pre_exec(|| {
            let size = libc::rlimit {
                rlim_cur: super::MAX_BYTES,
                rlim_max: super::MAX_BYTES,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &size) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    super::run(&mut command)?;
    output.rewind().ok()?;
    let mut signature = [0; 5];
    output.read_exact(&mut signature).ok()?;
    if &signature != b"%PDF-" {
        return None;
    }
    output.rewind().ok()?;
    Some(output)
}

#[cfg(windows)]
pub(super) fn print(name: &[u16], file: &mut File) -> Option<()> {
    use windows::{
        Win32::{
            Foundation::HANDLE,
            Storage::Xps::Printing::StartXpsPrintJob,
            System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
        },
        core::{PCWSTR, w},
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    let (mut job, mut stream) = (None, None);
    // SAFETY: queue name is the terminated string used by OpenPrinterW.
    // COM and output pointers remain alive until the document is closed.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let _apartment = Apartment;
        StartXpsPrintJob(
            PCWSTR(name.as_ptr()),
            w!("Remote desktop"),
            PCWSTR::null(),
            HANDLE::default(),
            HANDLE::default(),
            &[],
            &mut job,
            &mut stream,
            std::ptr::null_mut(),
        )
        .ok()?;
        let job = job?;
        let submit = || -> Option<()> {
            let stream = stream?;
            let mut bytes = vec![0u8; 65536];
            loop {
                let size = file.read(&mut bytes).ok()?;
                if size == 0 {
                    return stream.Close().ok();
                }
                let mut written = 0;
                stream
                    .Write(bytes.as_ptr().cast(), size as u32, Some(&mut written))
                    .ok()
                    .ok()?;
                if written != size as u32 {
                    return None;
                }
            }
        };
        let status = submit();
        if status.is_none() {
            let _ = job.Cancel();
        }
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustrdp::xps::Driver;
    use std::io::{Seek, Write};
    #[test]
    fn a_print_ticket_round_trips_paper_orientation_and_no_private_driver_state() {
        let driver = Document;
        let source = driver.ticket(&[], &[]).unwrap();
        let landscape = String::from_utf8(source)
            .unwrap()
            .replace("Portrait", "Landscape")
            .replace("ISOA4", "NorthAmericaLetter");
        let mode = driver.devmode(&[], landscape.as_bytes()).unwrap();
        assert_eq!(mode.len(), 220);
        assert_eq!(mode[76..80], [2, 0, 1, 0]);
        let ticket = String::from_utf8(driver.ticket(&mode, &[]).unwrap()).unwrap();
        assert!(ticket.contains("Landscape") && ticket.contains("NorthAmericaLetter"));
        assert!(driver.capabilities(ticket.as_bytes()).unwrap().len() > ticket.len());
        assert!(driver.ticket(&mode[..219], &[]).is_none());
        assert!(driver.devmode(&[], b"<!DOCTYPE x><x/>").is_none());
        assert!(driver.devmode(&[], b"<not_a_ticket/>").is_none());
    }

    #[test]
    fn rejects_archives_with_external_resources_or_non_document_data() {
        fn archive(remote: bool) -> std::fs::File {
            let mut writer = zip::ZipWriter::new(tempfile::tempfile().unwrap());
            let external = if remote {
                r#" TargetMode="External""#
            } else {
                ""
            };
            for (name,data) in [
                ("[Content_Types].xml", r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="fdseq" ContentType="application/vnd.ms-package.xps-fixeddocumentsequence+xml"/></Types>"#.to_owned()),
                ("_rels/.rels",format!(r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="R1" Target="/Fixed.fdseq" Type="http://schemas.microsoft.com/xps/2005/06/fixedrepresentation"{external}/></Relationships>"#)),
                ("Fixed.fdseq","<FixedDocumentSequence/>".into())
            ]{
                writer.start_file(name,zip::write::SimpleFileOptions::default()).unwrap();
                writer.write_all(data.as_bytes()).unwrap();
            }
            writer.finish().unwrap()
        }
        let mut good = archive(false);
        validate(&mut good).unwrap();
        assert_eq!(good.stream_position().unwrap(), 0);
        assert!(validate(&mut archive(true)).is_none());
        let mut ordinary = tempfile::tempfile().unwrap();
        ordinary.write_all(b"%!PS-Adobe-3.0").unwrap();
        assert!(validate(&mut ordinary).is_none());
    }
}
