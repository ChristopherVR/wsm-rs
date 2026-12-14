//! The relay QEMU starts through WSL interop for macOS's connections to the host bridge
//! (`wsm_core::wsl::guest_forwards`), run as the real `wsm` binary.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener};
use std::process::{Command, Stdio};

#[test]
fn relay_carries_both_directions_without_waiting_for_newlines() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let mut req = [0u8; 18];
        c.read_exact(&mut req).unwrap();
        // No newline: the relay must pass it on before macOS sends anything else.
        c.write_all(b"partial reply").unwrap();
        let mut rest = Vec::new();
        c.read_to_end(&mut rest).unwrap();
        c.shutdown(Shutdown::Write).unwrap();
        (req.to_vec(), rest)
    });
    let mut relay = Command::new(env!("CARGO_BIN_EXE_wsm"))
        .args([wsm_core::wsl::RELAY_ARG, &port.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = relay.stdin.take().unwrap();
    let mut stdout = relay.stdout.take().unwrap();
    stdin.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    let mut reply = [0u8; 13];
    stdout.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"partial reply");
    stdin.write_all(b"bye").unwrap();
    drop(stdin);
    let mut tail = Vec::new();
    stdout.read_to_end(&mut tail).unwrap();
    assert!(tail.is_empty());
    assert!(relay.wait().unwrap().success());
    let (req, rest) = server.join().unwrap();
    assert_eq!(req, b"GET / HTTP/1.1\r\n\r\n");
    assert_eq!(rest, b"bye");
}
