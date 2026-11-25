//! IPC transport integration tests over real Unix-domain sockets.
//!
//! Framing tests run on any Unix target; the peer-credential test is gated on
//! Linux because it relies on `SO_PEERCRED`.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::process;

use hearth::error::{Error, IpcFramingError, ResourceLimitError};
use hearth::ipc::{Frame, FrameId, FrameKind, IpcConnection, IpcListener, MAX_PAYLOAD, SocketPath};
use hearth::platform::SocketPeer;

fn temp_socket_path() -> SocketPath {
    // `process::id()` is identical for every test in this binary, so an
    // atomic counter keeps paths unique across concurrently-running tests.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir();
    let path = dir.join(format!("hearth-ipc-test-{}-{}.sock", std::process::id(), n));
    SocketPath::new(path).expect("socket path")
}

#[test]
fn two_endpoints_exchange_framed_message() {
    let path = temp_socket_path();
    let mut listener = IpcListener::bind(&path).expect("bind");

    let client_stream = UnixStream::connect(path.as_path()).expect("client connect");
    let mut server = listener.accept().expect("accept");

    let frame = Frame::new(FrameKind(3), FrameId(9), vec![1, 2, 3, 4]).expect("frame");
    server.send_frame(&frame).expect("send");

    let mut client = IpcConnection::new(client_stream);
    let received = client.recv_frame().expect("recv");
    assert_eq!(received, frame);
}

#[test]
fn oversized_frame_is_rejected() {
    let too_big = vec![0u8; MAX_PAYLOAD + 1];
    let err = Frame::new(FrameKind(1), FrameId(1), too_big).unwrap_err();
    assert!(matches!(
        err,
        Error::ResourceLimit(ResourceLimitError::FrameTooLarge { .. })
    ));
}

#[test]
fn malformed_frame_header_is_rejected() {
    let path = temp_socket_path();
    let mut listener = IpcListener::bind(&path).expect("bind");

    let mut client = UnixStream::connect(path.as_path()).expect("client connect");
    let mut server = listener.accept().expect("accept");

    // Send a header with an unsupported version.
    let mut header = [0u8; 16];
    header[0] = 1; // version != PROTOCOL_VERSION
    client.write_all(&header).expect("write bad header");

    let err = server.recv_frame().unwrap_err();
    assert!(
        matches!(err, Error::Framing(IpcFramingError::BadVersion { .. })),
        "expected BadVersion, got {err:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn peer_credential_trait_shape_reports_current_process() {
    use hearth::platform::{PeerCredentials, PeerPid};

    let (a, b) = UnixStream::pair().expect("socketpair");

    // Both ends are owned by this process, so each reports this process's pid.
    let creds_a: PeerCredentials = a.peer_credentials().expect("peer credentials a");
    let creds_b: PeerCredentials = b.peer_credentials().expect("peer credentials b");
    assert_eq!(creds_a, creds_b);
    assert_eq!(
        creds_a.pid,
        PeerPid(process::id() as u32),
        "peer pid should equal this process id"
    );
    assert!(creds_a.uid.0 > 0, "peer uid should be set");
}
