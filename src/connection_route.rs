//! Resolve persisted gateway references at the connection boundary. Workers only
//! receive an owned destination paired with a complete route; credentials and
//! destination configuration cannot subsequently drift apart.
use crate::config::{
    DatabaseConfig, ElasticsearchConfig, PveConfig, RdpConfig, RedisConfig, Secret, TelnetConfig,
    VpnGateway,
};

use crate::session::{
    FailureKind, HostKeyChallenge, SshOptions, TunnelConnector, VpnRoute, stream::NetworkStream,
};

#[derive(Clone)]
pub(crate) enum Route<T> {
    Direct,
    Ssh(T),
    Vpn(VpnRoute),
}

pub(crate) struct Prepared<C, T> {
    destination: C,
    route: Route<T>,
}

pub(crate) trait Destination {
    fn requires_ssh(&self) -> bool;
    fn vpn(&self) -> Option<&VpnGateway>;
}
macro_rules! destination {
    ($($config:ty),+ $(,)?) => {$ (
        impl Destination for $config {
            fn requires_ssh(&self) -> bool { self.ssh_profile.is_some() }
            fn vpn(&self) -> Option<&VpnGateway> { self.vpn.as_ref() }
        }
    )+};
}
destination!(
    RdpConfig,
    RedisConfig,
    ElasticsearchConfig,
    PveConfig,
    TelnetConfig
);
impl Destination for DatabaseConfig {
    fn vpn(&self) -> Option<&VpnGateway> {
        self.server()?.vpn.as_ref()
    }
    fn requires_ssh(&self) -> bool {
        self.server()
            .is_some_and(|server| server.ssh_profile.is_some())
    }
}

#[derive(Debug)]
pub(crate) struct RouteMismatch;

impl<C: Destination, T> Prepared<C, T> {
    pub(crate) fn resolve(destination: C, ssh: Option<T>) -> Result<Self, RouteMismatch> {
        Self::with_vpn(destination, ssh, VpnRoute::from)
    }

    pub(crate) fn for_probe(
        destination: C,
        ssh: Option<T>,
        secret: Option<Secret>,
    ) -> Result<Self, RouteMismatch> {
        if secret.is_some() && destination.vpn().is_none() {
            return Err(RouteMismatch);
        }
        Self::with_vpn(destination, ssh, |gateway| {
            VpnRoute::for_probe(gateway, secret)
        })
    }

    fn with_vpn(
        destination: C,
        ssh: Option<T>,
        vpn: impl FnOnce(VpnGateway) -> VpnRoute,
    ) -> Result<Self, RouteMismatch> {
        let route = match (destination.requires_ssh(), ssh, destination.vpn()) {
            (false, None, None) => Route::Direct,
            (true, Some(ssh), None) => Route::Ssh(ssh),
            (false, None, Some(gateway)) => Route::Vpn(vpn(gateway.clone())),
            _ => return Err(RouteMismatch),
        };
        Ok(Self { destination, route })
    }
}
impl<T> Prepared<RedisConfig, T> {
    /// Explicit ephemeral routing, without a persisted gateway reference.
    pub(crate) fn via_ssh(destination: RedisConfig, ssh: T) -> Result<Self, RouteMismatch> {
        if destination.vpn.is_some() {
            return Err(RouteMismatch);
        }
        Ok(Self {
            destination,
            route: Route::Ssh(ssh),
        })
    }
}
impl<C, T> Prepared<C, T> {
    pub(crate) fn destination(&self) -> &C {
        &self.destination
    }
    pub(crate) fn into_parts(self) -> (C, Route<T>) {
        (self.destination, self.route)
    }
    /// Resolve credentials into a live tunnel without separating the route from
    /// its destination or rechecking the persisted profile reference.
    pub(crate) async fn try_map_ssh<U, E>(
        self,
        open: impl AsyncFnOnce(T) -> Result<U, E>,
    ) -> Result<Prepared<C, U>, E> {
        let route = match self.route {
            Route::Direct => Route::Direct,
            Route::Vpn(vpn) => Route::Vpn(vpn),
            Route::Ssh(ssh) => Route::Ssh(open(ssh).await?),
        };
        Ok(Prepared {
            destination: self.destination,
            route,
        })
    }
}
pub(crate) type NetworkRoute = Route<TunnelConnector>;
pub(crate) type SshRoute = (SshOptions, tokio::sync::mpsc::Sender<HostKeyChallenge>);

impl<C> Prepared<C, SshRoute> {
    pub(crate) async fn connect_ssh(
        self,
        stop: tokio_util::sync::CancellationToken,
    ) -> Result<(C, NetworkRoute), (FailureKind, String)> {
        self.try_map_ssh(async |(options, trust)| {
            crate::session::connect_tunnel(options, trust, stop).await
        })
        .await
        .map(Prepared::into_parts)
    }
}

pub(crate) enum OpenError {
    Direct(std::io::Error),
    Ssh(FailureKind, String),
    Vpn(String),
}

impl NetworkRoute {
    /// Keep the destination hostname intact until the selected transport resolves it.
    pub(crate) async fn open(&self, host: &str, port: u16) -> Result<NetworkStream, OpenError> {
        match self {
            Self::Direct => tokio::net::TcpStream::connect((host, port))
                .await
                .map(NetworkStream::Tcp)
                .map_err(OpenError::Direct),
            Self::Ssh(tunnel) => tunnel
                .open(host.to_owned(), port)
                .await
                .map(NetworkStream::Ssh)
                .map_err(|(kind, message)| OpenError::Ssh(kind, message)),
            Self::Vpn(vpn) => Box::pin(vpn.open(host, port)).await.map_err(OpenError::Vpn),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{SqlConfig, SqliteConfig, Uuid};

    fn check<C: Destination>(direct: C, routed: C) {
        assert!(Prepared::<_, ()>::resolve(direct, Some(())).is_err());
        assert!(Prepared::<_, ()>::resolve(routed, None).is_err());
    }
    #[test]
    fn a_destination_cannot_have_both_a_vpn_and_an_ssh_tunnel() {
        let config = RdpConfig {
            ssh_profile: Some(Uuid::new_v4()),
            vpn: Some(crate::config::VpnGateway::WireGuard(
                crate::config::WireGuardGateway {
                    endpoint: "vpn.test:51820".into(),
                    credential: None,
                },
            )),
            ..Default::default()
        };
        assert!(Prepared::resolve(config, Some(())).is_err());
    }
    #[test]
    fn route_mismatches_are_rejected_at_the_boundary_for_every_remote_protocol() {
        let id = Some(Uuid::new_v4());
        check(
            PveConfig::default(),
            PveConfig {
                ssh_profile: id,
                ..Default::default()
            },
        );
        check(
            RdpConfig::default(),
            RdpConfig {
                ssh_profile: id,
                ..Default::default()
            },
        );
        check(
            TelnetConfig::default(),
            TelnetConfig {
                ssh_profile: id,
                ..Default::default()
            },
        );
        check(
            RedisConfig::default(),
            RedisConfig {
                ssh_profile: id,
                ..Default::default()
            },
        );
        check(
            ElasticsearchConfig::default(),
            ElasticsearchConfig {
                ssh_profile: id,
                ..Default::default()
            },
        );
        for engine in [
            DatabaseConfig::Mysql,
            DatabaseConfig::Postgres,
            DatabaseConfig::ClickHouse,
        ] {
            check(
                engine(SqlConfig::mysql()),
                engine(SqlConfig {
                    ssh_profile: id,
                    ..SqlConfig::mysql()
                }),
            );
        }
        assert!(
            Prepared::resolve(DatabaseConfig::Sqlite(SqliteConfig::default()), Some(())).is_err()
        );
    }
    #[tokio::test]
    async fn resolving_transport_keeps_the_destination_and_never_opens_a_direct_route() {
        let direct = Prepared::<_, ()>::resolve(RdpConfig::default(), None).unwrap();
        let direct = direct
            .try_map_ssh(async |_| -> Result<(), ()> { panic!("direct route opened SSH") })
            .await
            .unwrap();
        assert!(matches!(direct.into_parts().1, Route::Direct));
        let config = RdpConfig {
            host: "remote.test".into(),
            ssh_profile: Some(Uuid::new_v4()),
            ..Default::default()
        };
        let connection = Prepared::resolve(config, Some("credentials")).unwrap();
        let (destination, route) = connection
            .try_map_ssh(async |credentials| {
                assert_eq!(credentials, "credentials");
                Ok::<_, ()>("tunnel")
            })
            .await
            .unwrap()
            .into_parts();
        assert_eq!(destination.host, "remote.test");
        assert!(matches!(route, Route::Ssh("tunnel")));
    }
}
