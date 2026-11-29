//! Concrete IPC transport over connected Unix-domain stream sockets.
//!
//! `std::os::unix::net` types are encapsulated: callers interact with frames
//! and socket paths only. No `std::os::unix` type appears in the public API.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};

use crate::error::{Error, IpcFramingError, PlatformError};
use crate::ipc::{
    BodyAck, BodyCancel, BodyChunkRequest, BodyChunkResponse, Frame, HEADER_LEN, PROTOCOL_VERSION,
    SocketPath,
};

// ADR-0002 Accepted: Unix-domain sockets for local IPC. Stream sockets require
// explicit framing, which is provided by [`crate::ipc::Frame`].

/// A Unix-domain socket listener for IPC.
pub struct IpcListener {
    listener: UnixListener,
    path: SocketPath,
}

impl IpcListener {
    /// Bind to `path`, removing any stale socket file first.
    ///
    /// There is a TOCTOU between removing a stale file and binding; for local
    /// supervisor/worker sockets this is the standard approach, and the
    /// socket's filesystem permissions are set separately by the platform
    /// adapter.
    pub fn bind(path: &SocketPath) -> Result<Self, Error> {
        let fs_path = path.as_path();
        let _ = std::fs::remove_file(fs_path);
        let listener = UnixListener::bind(fs_path)
            .map_err(|e| Error::Platform(PlatformError::SocketSetup(e)))?;
        Ok(Self {
            listener,
            path: path.clone(),
        })
    }

    /// The socket path this listener is bound to.
    pub fn path(&self) -> &SocketPath {
        &self.path
    }

    /// Accept the next connection.
    pub fn accept(&mut self) -> Result<IpcConnection, Error> {
        let (stream, _addr) = self.listener.accept().map_err(Error::Io)?;
        Ok(IpcConnection::new(stream))
    }
}

impl Drop for IpcListener {
    fn drop(&mut self) {
        // Best-effort removal of the socket file on drop.
        let _ = std::fs::remove_file(self.path.as_path());
    }
}

/// A framed IPC connection over a connected Unix-domain stream socket.
pub struct IpcConnection {
    stream: UnixStream,
}

impl IpcConnection {
    pub fn new(stream: UnixStream) -> Self {
        Self { stream }
    }

    /// Consume the connection and return the underlying UnixStream.
    pub fn into_inner(self) -> UnixStream {
        self.stream
    }

    /// Send a single frame. The entire frame is written before returning.
    pub fn send_frame(&mut self, frame: &Frame) -> Result<(), Error> {
        let mut buf = Vec::new();
        frame.encode(&mut buf)?;
        self.stream.write_all(&buf).map_err(Error::Io)?;
        Ok(())
    }

    /// Receive a single frame.
    ///
    /// Malformed or oversized frames return an error; the caller should close
    /// the connection. The declared payload length is validated before any
    /// payload memory is allocated, so a malicious peer cannot cause unbounded
    /// allocation (AGENTS.md rule 8).
    pub fn recv_frame(&mut self) -> Result<Frame, Error> {
        let mut header = [0u8; HEADER_LEN];
        self.stream.read_exact(&mut header).map_err(|e| {
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                IpcFramingError::ConnectionClosed
            } else {
                IpcFramingError::TruncatedHeader
            }
        })?;

        let (kind, _flags, correlation_id, payload_len) = Frame::decode_header(header)?;

        let mut payload = vec![0u8; payload_len.0 as usize];
        if !payload.is_empty() {
            self.stream.read_exact(&mut payload).map_err(|e| {
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    IpcFramingError::TruncatedPayload {
                        expected: payload_len.0,
                        got: 0,
                    }
                } else {
                    IpcFramingError::TruncatedHeader
                }
            })?;
        }

        Ok(Frame {
            version: PROTOCOL_VERSION,
            kind,
            flags: 0,
            correlation_id,
            payload,
        })
    }

    // --- ADR-0006: Streaming body support ------------------------------------

    /// Send a body chunk frame.
    pub fn send_body_chunk_request(&mut self, chunk: BodyChunkRequest) -> Result<(), Error> {
        let frame = chunk.into_frame()?;
        self.send_frame(&frame)
    }

    /// Receive a body chunk request frame.
    pub fn recv_body_chunk_request(&mut self) -> Result<BodyChunkRequest, Error> {
        let frame = self.recv_frame()?;
        BodyChunkRequest::from_frame(&frame)
    }

    /// Send a body chunk response frame.
    pub fn send_body_chunk_response(&mut self, chunk: BodyChunkResponse) -> Result<(), Error> {
        let frame = chunk.into_frame()?;
        self.send_frame(&frame)
    }

    /// Receive a body chunk response frame.
    pub fn recv_body_chunk_response(&mut self) -> Result<BodyChunkResponse, Error> {
        let frame = self.recv_frame()?;
        BodyChunkResponse::from_frame(&frame)
    }

    /// Send a body acknowledgment frame.
    pub fn send_body_ack(&mut self, ack: BodyAck) -> Result<(), Error> {
        let frame = ack.into_frame()?;
        self.send_frame(&frame)
    }

    /// Receive a body acknowledgment frame.
    pub fn recv_body_ack(&mut self) -> Result<BodyAck, Error> {
        let frame = self.recv_frame()?;
        BodyAck::from_frame(&frame)
    }

    /// Send a body cancellation frame.
    pub fn send_body_cancel(&mut self, cancel: BodyCancel) -> Result<(), Error> {
        let frame = cancel.into_frame()?;
        self.send_frame(&frame)
    }

    /// Receive a body cancellation frame.
    pub fn recv_body_cancel(&mut self) -> Result<BodyCancel, Error> {
        let frame = self.recv_frame()?;
        BodyCancel::from_frame(&frame)
    }
}
