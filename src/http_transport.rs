use crate::connection_route::NetworkRoute;
use crate::session::stream::NetworkStream;
use std::{fmt, future::Future, io, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use ureq::unversioned::{
    resolver::{ResolvedSocketAddrs, Resolver},
    transport::{Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport},
};

pub(crate) fn tls_config(roots: ureq::tls::RootCerts) -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .root_certs(roots)
        .unversioned_rustls_crypto_provider(crate::tls_provider())
        .build()
}

/// DNS is performed by the selected route, never by the HTTP layer.
#[derive(Debug)]
pub(crate) struct RemoteResolver;
impl Resolver for RemoteResolver {
    fn resolve(
        &self,
        _: &ureq::http::Uri,
        _: &ureq::config::Config,
        _: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        let mut addresses = self.empty();
        addresses.push(([127, 0, 0, 1], 0).into());
        Ok(addresses)
    }
}

pub(crate) struct HttpConnector {
    pub(crate) handle: tokio::runtime::Handle,
    pub(crate) route: NetworkRoute,
    pub(crate) stop: CancellationToken,
}
impl fmt::Debug for HttpConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HttpConnector")
    }
}
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct VpnFailure(String);

pub(crate) fn vpn_failure(error: &ureq::Error) -> Option<String> {
    let ureq::Error::Io(error) = error else {
        return None;
    };
    Some(error.get_ref()?.downcast_ref::<VpnFailure>()?.0.clone())
}

impl Connector for HttpConnector {
    type Out = HttpTransport;
    fn connect(
        &self,
        details: &ConnectionDetails,
        _: Option<()>,
    ) -> std::result::Result<Option<HttpTransport>, ureq::Error> {
        let url =
            url::Url::parse(&details.uri.to_string()).map_err(|_| ureq::Error::ConnectionFailed)?;
        let host = url
            .host_str()
            .ok_or(ureq::Error::ConnectionFailed)?
            .trim_matches(['[', ']'])
            .to_owned();
        let port = url
            .port_or_known_default()
            .ok_or(ureq::Error::ConnectionFailed)?;
        let stream = wait(&self.handle, details.timeout, &self.stop, async {
            use crate::connection_route::OpenError;
            self.route
                .open(&host, port)
                .await
                .map_err(|error| match error {
                    OpenError::Direct(error) => error,
                    OpenError::Ssh(..) => io::Error::other("SSH channel failed"),
                    OpenError::Vpn(message) => io::Error::other(VpnFailure(message)),
                })
        })?;
        Ok(Some(HttpTransport {
            stream,
            handle: self.handle.clone(),
            buffers: LazyBuffers::new(16384, 16384),
            stop: self.stop.clone(),
        }))
    }
}

pub(crate) struct HttpTransport {
    handle: tokio::runtime::Handle,
    stream: NetworkStream,
    buffers: LazyBuffers,
    pub(crate) stop: CancellationToken,
}
impl fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HttpTransport")
    }
}
impl Transport for HttpTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }
    fn transmit_output(
        &mut self,
        amount: usize,
        timeout: NextTimeout,
    ) -> std::result::Result<(), ureq::Error> {
        wait(&self.handle, timeout, &self.stop, async {
            self.stream
                .write_all(&self.buffers.output()[..amount])
                .await?;
            self.stream.flush().await
        })
    }
    fn await_input(&mut self, timeout: NextTimeout) -> std::result::Result<bool, ureq::Error> {
        let count = wait(
            &self.handle,
            timeout,
            &self.stop,
            self.stream.read(self.buffers.input_append_buf()),
        )?;
        self.buffers.input_appended(count);
        Ok(count > 0)
    }
    // Requests own their transports; a cancelled/stale connection is never reused.
    fn is_open(&mut self) -> bool {
        false
    }
}

fn wait<T>(
    handle: &tokio::runtime::Handle,
    timeout: NextTimeout,
    stop: &CancellationToken,
    operation: impl Future<Output = io::Result<T>>,
) -> std::result::Result<T, ureq::Error> {
    let duration = timeout
        .not_zero()
        .map(|duration| *duration)
        .unwrap_or(Duration::from_secs(30));
    handle.block_on(async {
        tokio::select! {
            biased;
            _ = stop.cancelled() => Err(ureq::Error::Io(io::Error::new(io::ErrorKind::Interrupted, "Request cancelled"))),
            result = tokio::time::timeout(duration, operation) => match result {
                Ok(result) => result.map_err(ureq::Error::Io),
                Err(_) => Err(ureq::Error::Timeout(timeout.reason)),
            },
        }
    })
}
