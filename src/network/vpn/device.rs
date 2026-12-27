use crate::config::storage;
use std::{io, path::Path};
use url::Url;
use uuid::Uuid;

// Keep one random namespace in local state. Only the identifier derived for
// this HTTPS origin goes on the wire, even when the login uses a group path.
pub(super) fn gateway_id(state: &Path, gateway: &Url) -> io::Result<Uuid> {
    let namespace = local_namespace(&state.join("cstp-device"))?;
    Ok(Uuid::new_v5(
        &namespace,
        gateway.origin().ascii_serialization().as_bytes(),
    ))
}

fn local_namespace(path: &Path) -> io::Result<Uuid> {
    let read = || storage::read_optional(path).map_err(io::Error::other);
    let stored = match read()? {
        Some(value) => value,
        None => {
            let mut random = [0; 16];
            getrandom::fill(&mut random)
                .map_err(|_| io::Error::other("CSTP device ID generation failed"))?;
            let id = uuid::Builder::from_random_bytes(random).into_uuid();
            if storage::create_if_absent(path, id.to_string().as_bytes())
                .map_err(io::Error::other)?
            {
                return Ok(id);
            }
            read()?.ok_or_else(|| io::Error::other("CSTP device ID unavailable"))?
        }
    };
    Uuid::try_parse(&stored)
        .ok()
        .filter(|id| id.get_version() == Some(uuid::Version::Random))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid local CSTP device ID"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppPaths;

    #[test]
    fn identity_survives_restarts_and_is_scoped_to_the_gateway_and_local_state() {
        let root = tempfile::tempdir().unwrap();
        let paths = |profile: &str| AppPaths::discover(Some(root.path().join(profile))).unwrap();
        let id = |profile: &str, url: &str| {
            gateway_id(&paths(profile).state, &Url::parse(url).unwrap()).unwrap()
        };
        let first = id("a", "https://VPN.example.test:443/staff");
        assert_eq!(first, id("a", "https://vpn.example.test/other"));
        assert_ne!(first, id("a", "https://vpn.example.test:8443/"));
        assert_ne!(first, id("a", "https://other.example.test/"));
        assert_ne!(first, id("b", "https://vpn.example.test/"));
    }

    #[test]
    fn concurrent_first_connections_agree_on_one_identity() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        let gateway = Url::parse("https://vpn.example.test/").unwrap();
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let handles = std::array::from_fn::<_, 4, _>(|_| {
                scope.spawn(|| {
                    start.wait();
                    gateway_id(&state, &gateway).unwrap()
                })
            });
            let ids = handles.map(|worker| worker.join().unwrap());
            assert!(ids.iter().all(|id| id == &ids[0]));
            assert_eq!(gateway_id(&state, &gateway).unwrap(), ids[0]);
        });
    }

    #[test]
    fn corrupt_identity_never_gets_silently_replaced() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        let file = state.join("cstp-device");
        storage::write_atomic(&file, b"invalid").unwrap();
        let gateway = Url::parse("https://vpn.example.test/").unwrap();
        assert_eq!(
            gateway_id(&state, &gateway).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(std::fs::read(file).unwrap(), b"invalid");
    }
}
