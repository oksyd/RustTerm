//! One connection attempt, shared by probes, interactive launches and retries.
//! The observer only receives protocol stages. Credentials, addresses and server
//! messages never enter this channel.
use tokio::sync::watch;

/// A connection phase, without addresses, account names or protocol payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionStage {
    Resolve,
    Connect,
    SshTunnel,
    SocketSetup,
    Negotiation,
    Tls,
    Authentication,
    SessionSetup,
    Session,
    Multitransport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Vpn,
    Proxy,
    /// One-based position in the configured chain.
    Jump(usize),
    Ssh,
    SshAuthentication,
    Shell,
    Destination,
    Service,
    DatabaseFile,
    Rdp(ConnectionStage),
}

/// Positive transport evidence only. Login, trust and direct-tcpip failures
/// belong to individual connections and never identify a shared outage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SshOutage {
    Jump(usize),
    Gateway,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Path {
    pub completed: Vec<Step>,
    pub current: Option<Step>,
    pub ready: bool,
    pub ssh_outage: Option<SshOutage>,
    /// Only a negative SSH password reply, never an I/O or MFA failure.
    pub ssh_password_rejected: bool,
}

/// Like a tracing span, the reporter is scoped to a single future. Propagate
/// it explicitly across executor boundaries, never to unrelated background jobs.
#[derive(Clone, Default)]
pub struct Progress(Option<watch::Sender<Path>>);

tokio::task_local! {
    static ATTEMPT: Progress;
}

impl Progress {
    pub fn channel() -> (Self, watch::Receiver<Path>) {
        let (send, receive) = watch::channel(Path::default());
        (Self(Some(send)), receive)
    }

    pub fn current() -> Self {
        ATTEMPT.try_with(Clone::clone).unwrap_or_default()
    }

    pub fn enter<T>(&self, start: impl FnOnce() -> T) -> T {
        ATTEMPT.sync_scope(self.clone(), start)
    }

    pub fn track<F: Future>(self, work: F) -> impl Future<Output = F::Output> {
        ATTEMPT.scope(self, work)
    }

    pub fn inherit<F: Future>(work: F) -> impl Future<Output = F::Output> {
        Self::current().track(work)
    }

    /// Capture the caller before handing the connection future to another executor.
    pub fn connecting<T, E>(
        work: impl Future<Output = Result<T, E>>,
    ) -> impl Future<Output = Result<T, E>> {
        Self::inherit(async move {
            let value = work.await?;
            Self::ready();
            Ok(value)
        })
    }

    fn update(change: impl FnOnce(&mut Path)) {
        let _ = ATTEMPT.try_with(|attempt| {
            if let Some(send) = &attempt.0 {
                send.send_if_modified(|path| {
                    if path.ready {
                        return false;
                    }
                    change(path);
                    true
                });
            }
        });
    }

    pub(crate) fn ready() {
        Self::update(|path| {
            path.ssh_outage = None;
            path.current = None;
            path.ready = true;
        });
    }

    pub(crate) fn ssh_unreachable() {
        Self::update(|path| {
            path.ssh_outage = match path.current {
                Some(Step::Ssh) => Some(SshOutage::Gateway),
                Some(Step::Jump(index)) => Some(SshOutage::Jump(index)),
                _ => None,
            };
        });
    }

    pub(crate) fn ssh_password_rejected() {
        Self::update(|path| {
            if path.current == Some(Step::SshAuthentication) {
                path.ssh_password_rejected = true;
            }
        });
    }

    pub(crate) fn tunnel_lost(&self) {
        if let Some(send) = &self.0 {
            send.send_if_modified(|path| {
                if !path.ready || path.ssh_outage.is_some() {
                    return false;
                }
                path.ssh_outage = Some(SshOutage::Gateway);
                true
            });
        }
    }
}

impl Step {
    /// Return to the enclosing handshake only after this part of the route succeeds.
    pub(crate) async fn during<T, E>(
        self,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let parent = ATTEMPT
            .try_with(|progress| progress.0.as_ref().and_then(|tx| tx.borrow().current))
            .ok()
            .flatten();
        if parent == Some(self) {
            return work.await;
        }
        self.begin();
        let result = work.await.inspect_err(|_| {
            // A proxy can accept the login but fail to reach the SSH endpoint.
            // The target behind that endpoint has not been contacted yet.
            if let (Self::Proxy, Some(hop @ (Self::Jump(_) | Self::Ssh))) = (self, parent) {
                Progress::update(|path| {
                    if path.current == Some(Self::Destination) {
                        path.current = Some(hop);
                    }
                });
            }
        })?;
        self.passed();
        if let Some(parent) = parent {
            parent.begin();
        }
        Ok(result)
    }

    pub(crate) fn begin(self) {
        Progress::update(|path| {
            // A certificate decision or broker redirect can reopen the socket.
            // Keep successful parent steps, but not the superseded handshake.
            if let Some(restart) = path.completed.iter().position(|step| *step == self) {
                path.completed.truncate(restart);
            }
            path.ssh_outage = None;
            path.ssh_password_rejected = false;
            path.current = Some(self);
        });
    }

    pub(crate) fn passed(self) {
        Progress::update(|path| {
            if path.current == Some(self) {
                path.completed.push(self);
                path.current = None;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unreachable_hops_and_lost_established_tunnels_report_an_outage() {
        let (attempt, path) = Progress::channel();
        attempt.enter(|| {
            for step in [
                Step::Vpn,
                Step::Proxy,
                Step::SshAuthentication,
                Step::Destination,
                Step::Service,
            ] {
                step.begin();
                Progress::ssh_unreachable();
                attempt.tunnel_lost();
                assert_eq!(path.borrow().ssh_outage, None);
            }
            Step::Jump(2).begin();
            Progress::ssh_unreachable();
            assert_eq!(path.borrow().ssh_outage, Some(SshOutage::Jump(2)));
            Step::Ssh.begin();
            assert_eq!(path.borrow().ssh_outage, None);
            Progress::ssh_unreachable();
            assert_eq!(path.borrow().ssh_outage, Some(SshOutage::Gateway));
            Progress::ready();
            assert_eq!(path.borrow().ssh_outage, None);
        });
        attempt.tunnel_lost();
        assert_eq!(path.borrow().ssh_outage, Some(SshOutage::Gateway));
    }

    #[tokio::test]
    async fn concurrent_attempts_and_reopened_handshakes_keep_independent_routes() {
        let (desktop, first) = Progress::channel();
        let (database, second) = Progress::channel();
        let tls = Step::Rdp(ConnectionStage::Tls);
        let ((), result) = tokio::join!(
            desktop.track(async {
                Step::Ssh.begin();
                Step::Vpn.during(async { Ok::<(), ()>(()) }).await.unwrap();
                Step::Ssh.passed();
                for _ in 0..2 {
                    Step::Destination.begin();
                    tokio::task::yield_now().await;
                    Step::Destination.passed();
                    tls.begin();
                    tls.passed();
                }
                Step::Rdp(ConnectionStage::Authentication).begin();
            }),
            database.track(async {
                Step::Service.begin();
                Step::Destination
                    .during(async {
                        tokio::task::yield_now().await;
                        Err::<(), _>("refused")
                    })
                    .await
            })
        );
        assert_eq!(result, Err("refused"));
        assert_eq!(
            first.borrow().completed,
            [Step::Vpn, Step::Ssh, Step::Destination, tls]
        );
        assert_eq!(
            first.borrow().current,
            Some(Step::Rdp(ConnectionStage::Authentication))
        );
        assert_eq!(second.borrow().current, Some(Step::Destination));
        assert!(second.borrow().completed.is_empty());
    }
}
