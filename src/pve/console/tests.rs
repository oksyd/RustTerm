use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A QEMU-shaped RFB 3.8 peer exercises the normal console authentication,
/// requested pixel layout, display update, input and cancellation paths.
#[tokio::test]
async fn qemu_console_authenticates_displays_a_frame_and_sends_guest_input() {
    timeout(Duration::from_secs(5), exercise_rfb_peer())
        .await
        .unwrap();
}

async fn exercise_rfb_peer() {
    let (stream, mut guest) = tokio::io::duplex(4096);
    let (commands, input) = mpsc::channel(8);
    let (display, mut frames) = watch::channel(Display::Connecting);
    let client = tokio::spawn(async move {
        rfb(
            stream,
            crate::config::Secret::new("12345678:long-legacy-ticket".into()),
            input,
            &display,
        )
        .await
    });
    guest.write_all(b"RFB 003.008\n").await.unwrap();
    let mut version = [0; 12];
    guest.read_exact(&mut version).await.unwrap();
    assert_eq!(&version, b"RFB 003.008\n");
    guest.write_all(&[1, 2]).await.unwrap(); // VNC authentication
    assert_eq!(guest.read_u8().await.unwrap(), 2);
    guest
        .write_all(&(0..16).collect::<Vec<u8>>())
        .await
        .unwrap();
    let mut response = [0; 16];
    guest.read_exact(&mut response).await.unwrap();
    // DES-ECB with the VNC bit-reversed key for the first 8 ticket bytes.
    assert_eq!(
        response,
        [
            131, 221, 43, 77, 189, 4, 54, 127, 40, 87, 143, 221, 91, 20, 39, 64
        ]
    );
    guest.write_all(&[0; 4]).await.unwrap();
    assert_eq!(guest.read_u8().await.unwrap(), 1); // shared session
    guest.write_all(&[0, 2, 0, 1]).await.unwrap();
    let format = Vec::from(PixelFormat::bgra());
    guest.write_all(&format).await.unwrap();
    guest
        .write_all(&[0, 0, 0, 4, b'Q', b'E', b'M', b'U'])
        .await
        .unwrap();
    let mut set_format = [0; 20];
    guest.read_exact(&mut set_format).await.unwrap();
    assert_eq!(set_format[..4], [0, 0, 0, 0]);
    assert_eq!(&set_format[4..], format.as_slice());
    assert_eq!(guest.read_u16().await.unwrap(), 0x0200);
    let count = guest.read_u16().await.unwrap();
    let mut encodings = vec![];
    for _ in 0..count {
        encodings.push(guest.read_i32().await.unwrap());
    }
    assert!(encodings.contains(&16));
    assert!(encodings.contains(&0));
    let mut first = [0; 10];
    guest.read_exact(&mut first).await.unwrap();
    assert_eq!(first, [3, 0, 0, 0, 0, 0, 0, 2, 0, 1]);
    guest
        .write_all(&[
            0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0, 1, 2, 3, 0, 4, 5, 6, 0,
        ])
        .await
        .unwrap();
    loop {
        frames.changed().await.unwrap();
        if matches!(&*frames.borrow_and_update(),Display::Frame(f) if f.tiles[0].bgra.as_slice()==[1,2,3,255,4,5,6,255])
        {
            break;
        }
    }
    commands.send(Input::Key(0xffff, true)).await.unwrap();
    commands.send(Input::Pointer(1, 0, 1)).await.unwrap();
    loop {
        match guest.read_u8().await.unwrap() {
            3 => {
                let mut tail = [0; 9];
                guest.read_exact(&mut tail).await.unwrap();
            }
            4 => {
                let mut tail = [0; 7];
                guest.read_exact(&mut tail).await.unwrap();
                assert_eq!(tail, [1, 0, 0, 0, 0, 255, 255]);
                break;
            }
            kind => panic!("unexpected client message {kind}"),
        }
    }
    let mut pointer = [0; 6];
    guest.read_exact(&mut pointer).await.unwrap();
    assert_eq!(pointer, [5, 1, 0, 1, 0, 0]);
    drop(commands);
    assert!(client.await.unwrap().is_ok());
    assert_eq!(guest.read(&mut first).await.unwrap(), 0);
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires qemu-system-x86_64; exercises a real diskless guest"]
async fn connects_to_a_real_qemu_vnc_display() {
    timeout(Duration::from_secs(15), exercise_real_display())
        .await
        .unwrap();
}

#[cfg(unix)]
async fn exercise_real_display() {
    use std::process::Stdio;
    let directory = tempfile::tempdir().unwrap();
    let socket_path = directory.path().join("console.sock");
    let endpoint = format!("unix:{},password-secret=console", socket_path.display());
    let mut qemu = tokio::process::Command::new("qemu-system-x86_64")
        .args([
            "-no-user-config",
            "-nodefaults",
            "-machine",
            "pc,accel=tcg",
            "-m",
            "32",
            "-vga",
            "std",
            "-display",
            "none",
            "-nic",
            "none",
            "-monitor",
            "none",
            "-serial",
            "none",
            "-object",
            "secret,id=console,data=12345678",
            "-vnc",
            &endpoint,
        ])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let mut socket = loop {
        match tokio::net::UnixStream::connect(&socket_path).await {
            Ok(socket) => break socket,
            Err(_) => {
                assert!(
                    qemu.try_wait().unwrap().is_none(),
                    "QEMU exited before opening its display"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    let (stream, mut proxy) = tokio::io::duplex(128 * 1024);
    let relay =
        tokio::spawn(async move { tokio::io::copy_bidirectional(&mut socket, &mut proxy).await });
    let (commands, input) = mpsc::channel(8);
    let (display, mut frames) = watch::channel(Display::Connecting);
    let client = tokio::spawn(async move {
        rfb(
            stream,
            crate::config::Secret::new("12345678:ticket".into()),
            input,
            &display,
        )
        .await
    });
    loop {
        frames.changed().await.unwrap();
        // Actual SeaBIOS text pixels prove authentication AND ZRLE display.
        if let Display::Frame(frame) = &*frames.borrow_and_update()
            && frame.tiles.iter().any(|tile| {
                tile.bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[..3] != [0, 0, 0])
            })
        {
            break;
        }
    }
    commands.send(Input::Key(0xff0d, true)).await.unwrap();
    commands.send(Input::Key(0xff0d, false)).await.unwrap();
    drop(commands);
    client.await.unwrap().unwrap();
    qemu.kill().await.unwrap();
    let _ = relay.await.unwrap();
}
