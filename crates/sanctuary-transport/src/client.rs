//! Control-plane client: UDS (with anti-squatting `VerifyClientPeer`) or
//! TLS 1.3 mutual Ed25519. Responses decode additively (unknown fields OK).

use crate::{
    ControlEndpoint, TransportError, WaitResult,
    ipc::{self, BoxIo},
    util::coded,
};
use sanctuary_wire::{AttachFrame, MAX_FRAME_BYTES, Request, Response, WaitAck};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};

/// Fallback per-operation I/O timeout when a caller passes `Duration::ZERO`.
const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn effective_io_timeout(timeout: Duration) -> Duration {
    if timeout.is_zero() {
        DEFAULT_IO_TIMEOUT
    } else {
        timeout
    }
}

/// Read half of an `attach` stream. Partial frame bytes live in `pending`
/// (owned by the handle, not the future), and the only await point is the
/// cancel-safe `fill_buf`, after which bytes are moved and consumed
/// synchronously: dropping `recv` at any point never loses data.
pub(crate) struct AttachReaderInner {
    reader: BufReader<ReadHalf<BoxIo>>,
    pending: Vec<u8>,
}

impl AttachReaderInner {
    pub(crate) async fn recv(&mut self) -> Result<Option<AttachFrame>, TransportError> {
        let Self { reader, pending } = self;
        loop {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                if pending.is_empty() {
                    return Ok(None);
                }
                pending.clear();
                return Err(coded("invalid_frame"));
            }
            let (take, complete) = match available.iter().position(|b| *b == b'\n') {
                Some(pos) => (pos + 1, true),
                None => (available.len(), false),
            };
            if pending.len().saturating_add(take) > MAX_FRAME_BYTES {
                reader.consume(take);
                pending.clear();
                return Err(coded("frame_too_large"));
            }
            pending.extend_from_slice(&available[..take]);
            reader.consume(take);
            if complete {
                let frame = std::mem::take(pending);
                return Ok(Some(serde_json::from_slice(&frame)?));
            }
        }
    }
}

/// Write half of an `attach` stream.
pub(crate) struct AttachWriterInner {
    writer: WriteHalf<BoxIo>,
}

impl AttachWriterInner {
    pub(crate) async fn send(&mut self, frame: &AttachFrame) -> Result<(), TransportError> {
        ipc::write_frame(&mut self.writer, frame).await
    }
}

pub(crate) struct AttachInner {
    pub reader: AttachReaderInner,
    pub writer: AttachWriterInner,
}

pub(crate) async fn connect(
    endpoint: &ControlEndpoint,
    timeout: Duration,
) -> Result<BoxIo, TransportError> {
    let timeout = effective_io_timeout(timeout);
    match endpoint {
        ControlEndpoint::Unix(path) => Ok(Box::new(ipc::connect_unix(path, timeout).await?)),
        ControlEndpoint::Tls {
            addr,
            identity_path,
        } => Ok(Box::new(
            crate::tls::connect(addr, identity_path, timeout).await?,
        )),
    }
}

async fn write_line(io: &mut BoxIo, line: &[u8], timeout: Duration) -> Result<(), TransportError> {
    let mut frame = line.strip_suffix(b"\n").unwrap_or(line).to_vec();
    if frame.contains(&b'\n') {
        return Err(coded("invalid_frame"));
    }
    frame.push(b'\n');
    if frame.len() > MAX_FRAME_BYTES {
        return Err(coded("frame_too_large"));
    }
    let write = async {
        io.write_all(&frame).await?;
        io.flush().await
    };
    match tokio::time::timeout(timeout, write).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(coded("host_request_unknown")),
    }
}

async fn read_response<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    timeout: Option<Duration>,
) -> Result<Response, TransportError> {
    let read = ipc::read_frame(reader);
    let frame = match timeout {
        Some(t) => tokio::time::timeout(t, read)
            .await
            .map_err(|_| coded("host_response_unknown"))?,
        None => read.await,
    };
    match frame {
        Ok(Some(frame)) => {
            serde_json::from_slice(&frame).map_err(|_| coded("host_response_unknown"))
        }
        Ok(None) => Err(coded("host_response_unknown")),
        Err(e) if e.code() == "frame_too_large" => Err(e),
        Err(_) => Err(coded("host_response_unknown")),
    }
}

pub(crate) async fn raw_request(
    endpoint: &ControlEndpoint,
    timeout: Duration,
    line: &[u8],
) -> Result<Response, TransportError> {
    let timeout = effective_io_timeout(timeout);
    let mut io = connect(endpoint, timeout).await?;
    write_line(&mut io, line, timeout).await?;
    let mut reader = BufReader::with_capacity(MAX_FRAME_BYTES, io);
    read_response(&mut reader, Some(timeout)).await
}

pub(crate) async fn request(
    endpoint: &ControlEndpoint,
    timeout: Duration,
    req: &Request,
) -> Result<Response, TransportError> {
    let line = sanctuary_wire::to_go_json(req)?;
    raw_request(endpoint, timeout, line.as_bytes()).await
}

/// Two-phase Tier-1 wait: receive a `WaitDelivery`, ACK it, expect `acked`.
pub(crate) async fn wait(
    endpoint: &ControlEndpoint,
    timeout: Duration,
    execution: &str,
    wait_timeout: Duration,
) -> Result<WaitResult, TransportError> {
    let timeout = effective_io_timeout(timeout);
    let mut io = connect(endpoint, timeout).await?;
    let req = Request {
        op: "wait".to_owned(),
        execution: execution.to_owned(),
        wait_timeout_ms: i64::try_from(wait_timeout.as_millis()).unwrap_or(i64::MAX),
        ..Request::default()
    };
    write_line(&mut io, sanctuary_wire::to_go_json(&req)?.as_bytes(), timeout).await?;
    let (r, mut w) = tokio::io::split(io);
    let mut reader = BufReader::with_capacity(MAX_FRAME_BYTES, r);
    let overall = if wait_timeout.is_zero() {
        None
    } else {
        Some(wait_timeout.saturating_add(timeout))
    };
    let first = read_response(&mut reader, overall).await?;
    match (first.code.as_str(), first.wait_delivery) {
        ("ok", Some(delivery)) => {
            let ack = WaitAck {
                delivery_id: delivery.delivery_id.clone(),
            };
            let frame = ipc::encode(&ack)?;
            match tokio::time::timeout(timeout, async {
                w.write_all(&frame).await?;
                w.flush().await
            })
            .await
            {
                Ok(Ok(())) => {}
                _ => return Err(coded("host_request_unknown")),
            }
            let fin = read_response(&mut reader, Some(timeout)).await?;
            if fin.code != "acked" {
                return Err(TransportError::coded(fin.code.clone(), fin.code));
            }
            Ok(WaitResult::Delivered {
                delivery,
                state: fin.state,
            })
        }
        ("timeout", _) => Ok(WaitResult::Timeout { state: first.state }),
        (code, _) => Err(TransportError::coded(code, code)),
    }
}

pub(crate) async fn attach(
    endpoint: &ControlEndpoint,
    timeout: Duration,
    execution: &str,
    rows: u16,
    cols: u16,
) -> Result<(Response, AttachInner), TransportError> {
    let timeout = effective_io_timeout(timeout);
    let mut io = connect(endpoint, timeout).await?;
    let req = Request {
        op: "attach".to_owned(),
        execution: execution.to_owned(),
        attach_rows: rows,
        attach_cols: cols,
        ..Request::default()
    };
    write_line(&mut io, sanctuary_wire::to_go_json(&req)?.as_bytes(), timeout).await?;
    let (r, writer) = tokio::io::split(io);
    let mut reader = BufReader::with_capacity(MAX_FRAME_BYTES, r);
    let first = read_response(&mut reader, Some(timeout)).await?;
    if first.code != "ok" {
        return Err(TransportError::coded(first.code.clone(), first.code));
    }
    // Bytes already buffered behind the first response stay in `reader`.
    Ok((
        first,
        AttachInner {
            reader: AttachReaderInner {
                reader,
                pending: Vec::new(),
            },
            writer: AttachWriterInner { writer },
        },
    ))
}
