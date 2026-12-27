//! RFC 1928 CONNECT and RFC 1929 username/password negotiation.
use super::{NetworkStream, Target, invalid_response, key, target_failure, tr};
use std::net::IpAddr;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use zeroize::Zeroizing;

pub(super) async fn connect(
    mut socket: TcpStream,
    target: &Target,
    auth: Option<(&str, &str)>,
) -> Result<NetworkStream, String> {
    let method = if auth.is_some() { 2 } else { 0 };
    socket
        .write_all(&[5, 1, method])
        .await
        .map_err(|_| invalid_response())?;
    let mut reply = [0; 2];
    socket
        .read_exact(&mut reply)
        .await
        .map_err(|_| invalid_response())?;
    if reply[0] != 5 {
        return Err(invalid_response());
    }
    if reply[1] != method {
        return Err(tr(key::PROXY_AUTH_FAILED).into());
    }
    if let Some((username, password)) = auth {
        authenticate(&mut socket, username, password).await?;
    }
    let mut request = vec![5, 1, 0];
    match target.host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            request.push(1);
            request.extend(ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            request.push(4);
            request.extend(ip.octets());
        }
        Err(_) => {
            request.extend([3, target.host.len() as u8]);
            request.extend(target.host.as_bytes());
        }
    }
    request.extend(target.port.to_be_bytes());
    socket
        .write_all(&request)
        .await
        .map_err(|_| invalid_response())?;
    read_reply(&mut socket).await?;
    Ok(NetworkStream::Socks5(socket))
}

async fn authenticate(
    socket: &mut TcpStream,
    username: &str,
    password: &str,
) -> Result<(), String> {
    let mut packet = Zeroizing::new(Vec::with_capacity(3 + username.len() + password.len()));
    packet.extend([1, username.len() as u8]);
    packet.extend(username.as_bytes());
    packet.push(password.len() as u8);
    packet.extend(password.as_bytes());
    socket
        .write_all(&packet)
        .await
        .map_err(|_| invalid_response())?;
    let mut reply = [0; 2];
    socket
        .read_exact(&mut reply)
        .await
        .map_err(|_| invalid_response())?;
    match reply {
        [1, 0] => Ok(()),
        [1, _] => Err(tr(key::PROXY_AUTH_FAILED).into()),
        _ => Err(invalid_response()),
    }
}

async fn read_reply(socket: &mut TcpStream) -> Result<(), String> {
    let mut header = [0; 4];
    socket
        .read_exact(&mut header)
        .await
        .map_err(|_| invalid_response())?;
    let [5, status, 0, kind] = header else {
        return Err(invalid_response());
    };
    if status != 0 {
        let message = crate::trf!(key::PROXY_SOCKS_STATUS, status = status);
        return Err(if matches!(status, 2..=6 | 8) {
            target_failure(message)
        } else {
            message
        });
    }
    let size = match kind {
        1 => 4,
        4 => 16,
        3 => socket.read_u8().await.map_err(|_| invalid_response())? as usize,
        _ => return Err(invalid_response()),
    };
    if size == 0 {
        return Err(invalid_response());
    }
    // Consume exactly BND.ADDR and BND.PORT. The next byte can be a server greeting.
    let mut bound = [0; 255 + 2];
    socket
        .read_exact(&mut bound[..size + 2])
        .await
        .map_err(|_| invalid_response())?;
    Ok(())
}
