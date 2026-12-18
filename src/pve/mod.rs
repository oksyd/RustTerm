//! Authenticated QEMU guest management through the Proxmox VE HTTPS API.
mod auth;
pub mod console;
mod http;
mod tls;
pub use tls::CertificateChallenge;
#[cfg(test)]
mod tests;

use crate::{
    config::{PveConfig, Secret},
    i18n::{messages as key, tr},
    session::{AuthenticationChallenge, HostKeyChallenge, SshOptions},
};
use http::Transport;
use hyper::Method;
use serde::Deserialize;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{runtime::Runtime, sync::mpsc};
use tokio_util::sync::CancellationToken;

pub type Result<T> = std::result::Result<T, PveError>;
type CertificateSender = mpsc::Sender<CertificateChallenge>;
type PromptSender = mpsc::Sender<AuthenticationChallenge>;
type SshRoute = (SshOptions, mpsc::Sender<HostKeyChallenge>);

#[derive(Debug, thiserror::Error)]
pub enum PveError {
    #[error(transparent)]
    Config(#[from] crate::config::ConfigError),
    #[error("{}", tr(key::PVE_API_ROUTE))]
    Route,
    #[error("{0}")]
    Gateway(String),
    #[error("{}", tr(key::PVE_API_NETWORK))]
    Network,
    #[error("{}", tr(key::PVE_API_CERTIFICATE))]
    Certificate,
    #[error("{}", tr(key::PVE_API_CERTIFICATE_NAME))]
    CertificateName,
    #[error("{}", tr(key::PVE_API_CERTIFICATE_DATE))]
    CertificateDate,
    #[error("{}", tr(key::PVE_API_CERTIFICATE_CHANGED))]
    CertificateChanged,
    #[error("{}", tr(key::PVE_API_UNAUTHORIZED))]
    Unauthorized,
    #[error("{}", tr(key::PVE_API_PASSWORD_REJECTED))]
    PasswordRejected,
    #[error("{}", tr(key::PVE_API_SESSION_EXPIRED))]
    SessionExpired,
    #[error("{}", tr(key::PVE_API_FACTOR_REQUIRED))]
    FactorRequired,
    #[error("{}", tr(key::PVE_API_FACTOR_UNSUPPORTED))]
    UnsupportedFactor,
    #[error("{}", tr(key::PVE_API_FACTOR_REJECTED))]
    FactorRejected,
    #[error("{}", tr(key::CONNECTIONS_AUTHENTICATION_CANCELLED))]
    Cancelled,
    #[error("{}", tr(key::PVE_API_FORBIDDEN))]
    Forbidden,
    #[error("{message} (HTTP {0})", message=tr(key::PVE_API_HTTP))]
    Http(u16),
    #[error("{}", tr(key::PVE_API_RESPONSE))]
    Response,
    #[error("{}", tr(key::PVE_API_TIMEOUT))]
    Timeout,
    #[error("{}", tr(key::PVE_API_RUNTIME))]
    Runtime,
    #[error("{message} {0}", message=tr(key::PVE_API_TASK_FAILED))]
    Task(String),
    #[error("{}", tr(key::PVE_API_TASK_UNCONFIRMED))]
    Unconfirmed,
}

fn runtime() -> Result<&'static Runtime> {
    crate::session::runtime().map_err(|_| PveError::Runtime)
}

async fn on_runtime<T: Send + 'static>(
    operation: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let stop = CancellationToken::new();
    let _guard = stop.clone().drop_guard();
    let operation = crate::connection_progress::Progress::inherit(operation);
    let task = runtime()?.spawn(async move {
        tokio::select! {
            biased;
            _ = stop.cancelled() => Err(PveError::Runtime),
            result = operation => result,
        }
    });
    task.await.map_err(|_| PveError::Runtime)?
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vm {
    pub id: u32,
    pub name: String,
    pub node: String,
    pub status: VmStatus,
    pub cpus: u32,
    pub max_memory: u64,
}

impl Vm {
    pub fn display_name(&self) -> String {
        if self.name.is_empty() {
            self.label_with_id()
        } else {
            self.name.clone()
        }
    }

    pub fn label_with_id(&self) -> String {
        if self.name.is_empty() {
            format!("VM {}", self.id)
        } else {
            format!("{} (VM {})", self.name, self.id)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmStatus {
    Running,
    Stopped,
    Paused,
    Unknown,
}

impl VmStatus {
    fn parse(value: &str) -> Self {
        match value {
            "running" => Self::Running,
            "stopped" => Self::Stopped,
            "paused" | "suspended" => Self::Paused,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    Start,
    Shutdown,
    Stop,
}

impl PowerAction {
    fn api(self) -> (&'static str, &'static str, VmStatus) {
        match self {
            Self::Start => ("start", "", VmStatus::Running),
            Self::Shutdown => ("shutdown", "forceStop=0", VmStatus::Stopped),
            Self::Stop => ("stop", "", VmStatus::Stopped),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VmPermissions {
    pub power: bool,
    pub console: bool,
}

#[derive(Clone)]
pub struct PveClient {
    http: Arc<Transport>,
    version: Arc<str>,
}

impl PveClient {
    pub async fn connect(config: PveConfig, secret: Secret, ssh: Option<SshRoute>) -> Result<Self> {
        Self::open(config, secret, ssh, None, None, None).await
    }
    pub async fn connect_interactive(
        config: PveConfig,
        secret: Secret,
        ssh: Option<SshRoute>,
        authentication: PromptSender,
    ) -> Result<Self> {
        Self::connect_with_prompts(config, secret, ssh, authentication, None).await
    }

    pub async fn connect_with_prompts(
        config: PveConfig,
        secret: Secret,
        ssh: Option<SshRoute>,
        authentication: PromptSender,
        certificates: Option<CertificateSender>,
    ) -> Result<Self> {
        Self::open(
            config,
            secret,
            ssh,
            None,
            Some(authentication),
            certificates,
        )
        .await
    }

    pub(crate) async fn connect_for_probe(
        config: PveConfig,
        secret: Secret,
        ssh: Option<SshRoute>,
        vpn_secret: Option<Secret>,
        prompts: Option<PromptSender>,
        certificates: Option<CertificateSender>,
    ) -> Result<Self> {
        Self::open(config, secret, ssh, Some(vpn_secret), prompts, certificates).await
    }

    async fn open(
        config: PveConfig,
        secret: Secret,
        ssh: Option<SshRoute>,
        probe: Option<Option<Secret>>,
        prompts: Option<PromptSender>,
        certificates: Option<CertificateSender>,
    ) -> Result<Self> {
        on_runtime(async move {
            let http = Transport::new(config, secret, ssh, probe, prompts, certificates).await?;
            #[derive(Deserialize)]
            struct Version {
                version: String,
            }
            let version: Version = http.get(&["version"], &[]).await?;
            if version.version.is_empty()
                || version.version.len() > 128
                || version.version.chars().any(char::is_control)
            {
                return Err(PveError::Response);
            }
            Ok(Self {
                http: Arc::new(http),
                version: version.version.into(),
            })
        })
        .await
    }

    pub fn server_version(&self) -> &str {
        &self.version
    }

    pub async fn vms(&self) -> Result<Vec<Vm>> {
        let http = self.http.clone();
        on_runtime(async move {
            let resources: Vec<Resource> = http
                .get(&["cluster", "resources"], &[("type", "vm")])
                .await?;
            let mut guests = resources
                .into_iter()
                .filter_map(|resource| match resource {
                    Resource::Qemu(guest) if !guest.template => Some(guest),
                    _ => None,
                })
                .map(Vm::try_from)
                .collect::<Result<Vec<_>>>()?;
            guests.sort_unstable_by_key(|guest| guest.id);
            Ok(guests)
        })
        .await
    }

    pub async fn permissions(&self, vm: &Vm) -> Result<VmPermissions> {
        let path = format!("/vms/{}", vm.id);
        let http = self.http.clone();
        on_runtime(async move {
            // Values indicate privilege propagation. Even a non-propagating privilege grants access here.
            let rights: HashMap<String, HashMap<String, serde::de::IgnoredAny>> = http
                .get(&["access", "permissions"], &[("path", &path)])
                .await?;
            let grants = rights.get(&path);
            Ok(VmPermissions {
                power: grants.is_some_and(|p| p.contains_key("VM.PowerMgmt")),
                console: grants.is_some_and(|p| p.contains_key("VM.Console")),
            })
        })
        .await
    }

    pub async fn power(&self, vm: &Vm, action: PowerAction) -> Result<()> {
        let http = self.http.clone();
        let vm = vm.clone();
        on_runtime(async move {
            let id = vm.id.to_string();
            let (op, form, target) = action.api();
            let upid: String = http
                .submit_task(&["nodes", &vm.node, "qemu", &id, "status", op], form)
                .await?;
            let task_node = upid
                .strip_prefix("UPID:")
                .and_then(|s| s.split_once(':'))
                .map(|(n, _)| n)
                .filter(|node| valid_node(node))
                .ok_or(PveError::Unconfirmed)?;
            let monitor = async {
                loop {
                    let task: TaskStatus = http
                        .get(&["nodes", task_node, "tasks", &upid, "status"], &[])
                        .await
                        .map_err(|_| PveError::Unconfirmed)?;
                    match task.status.as_str() {
                        "running" => tokio::time::sleep(Duration::from_millis(750)).await,
                        "stopped" if task.exitstatus.as_deref() == Some("OK") => break,
                        "stopped" => {
                            return Err(PveError::Task(
                                task.exitstatus
                                    .ok_or(PveError::Unconfirmed)?
                                    .chars()
                                    .filter(|c| !c.is_control())
                                    .take(512)
                                    .collect(),
                            ));
                        }
                        _ => return Err(PveError::Unconfirmed),
                    }
                }
                let state: GuestStatus = http
                    .get(&["nodes", &vm.node, "qemu", &id, "status", "current"], &[])
                    .await
                    .map_err(|_| PveError::Unconfirmed)?;
                if VmStatus::parse(&state.status) == target {
                    Ok(())
                } else {
                    Err(PveError::Unconfirmed)
                }
            };
            tokio::time::timeout(Duration::from_secs(240), monitor)
                .await
                .map_err(|_| PveError::Unconfirmed)?
        })
        .await
    }

    async fn open_console_transport(&self, vm: &Vm) -> Result<ConsoleTransport> {
        let id = vm.id.to_string();
        let ticket: ConsoleTicket = self
            .http
            .post(&["nodes", &vm.node, "qemu", &id, "vncproxy"], "websocket=1")
            .await?;
        let port = match ticket.port {
            Port::Number(p) => p,
            Port::Text(s) => s.parse().map_err(|_| PveError::Response)?,
        };
        if port == 0 || ticket.ticket.is_empty() || ticket.ticket.len() > 8192 {
            return Err(PveError::Response);
        }
        let mut url = self.http.endpoint.url(
            &["nodes", &vm.node, "qemu", &id, "vncwebsocket"],
            &[("port", &port.to_string()), ("vncticket", &ticket.ticket)],
        )?;
        url.set_scheme("wss").map_err(|_| PveError::Response)?;
        let password = Secret::new(ticket.password.unwrap_or(ticket.ticket));
        let headers = self
            .http
            .authentication
            .headers(&self.http.endpoint, false)
            .await?;
        let stream = self.http.endpoint.open_tls().await?;
        Ok(ConsoleTransport {
            stream,
            url,
            headers,
            password,
        })
    }
}

struct ConsoleTransport {
    stream: tokio_rustls::client::TlsStream<crate::session::stream::NetworkStream>,
    url: url::Url,
    headers: hyper::HeaderMap,
    password: Secret,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Resource {
    #[serde(rename = "qemu")]
    Qemu(Guest),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Guest {
    #[serde(default, deserialize_with = "pve_boolean")]
    template: bool,
    vmid: Option<u32>,
    name: Option<String>,
    node: Option<String>,
    status: Option<String>,
    #[serde(default)]
    maxcpu: u32,
    #[serde(default)]
    maxmem: u64,
}

// PVE declares a boolean in the schema and also serializes Perl flags as JSON integers.
fn pve_boolean<'de, D: serde::Deserializer<'de>>(input: D) -> std::result::Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Flag {
        Boolean(bool),
        Integer(u8),
    }
    match Flag::deserialize(input)? {
        Flag::Boolean(value) => Ok(value),
        Flag::Integer(0) => Ok(false),
        Flag::Integer(1) => Ok(true),
        Flag::Integer(_) => Err(serde::de::Error::custom("expected a PVE boolean")),
    }
}

fn valid_node(node: &str) -> bool {
    !node.is_empty()
        && node.len() <= 253
        && node != "."
        && node != ".."
        && node
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

impl TryFrom<Guest> for Vm {
    type Error = PveError;
    fn try_from(r: Guest) -> Result<Self> {
        let id = r
            .vmid
            .filter(|id| PveConfig::VM_IDS.contains(id))
            .ok_or(PveError::Response)?;
        Ok(Self {
            id,
            name: r.name.as_deref().unwrap_or_default().trim().to_owned(),
            node: r.node.filter(|n| valid_node(n)).ok_or(PveError::Response)?,
            status: VmStatus::parse(r.status.as_deref().unwrap_or_default()),
            cpus: r.maxcpu,
            max_memory: r.maxmem,
        })
    }
}

#[derive(Deserialize)]
struct TaskStatus {
    status: String,
    exitstatus: Option<String>,
}
#[derive(Deserialize)]
struct GuestStatus {
    status: String,
}
#[derive(Deserialize)]
struct ConsoleTicket {
    ticket: String,
    password: Option<String>,
    port: Port,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Port {
    Number(u16),
    Text(String),
}
