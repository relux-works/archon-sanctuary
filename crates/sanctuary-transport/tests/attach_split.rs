//! `attach` client halves: `into_split` and cancel-safe `recv_frame`.

mod common;
use common::*;
use sanctuary_transport::ControlClient;
use sanctuary_wire::{AttachFrame, GoBytes, Response};
use std::time::{Duration, Instant};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    sync::oneshot,
};

fn frame(kind: &str, data: &[u8]) -> AttachFrame {
    AttachFrame { kind: kind.to_owned(), data: GoBytes::from(data.to_vec()), ..AttachFrame::default() }
}

/// Fake host: answers the attach request with `ok`, then writes `first` in
/// two halves 400 ms apart, then `second` whole; reports the first input
/// frame line it receives.
async fn fake_attach_host(
    sock: std::path::PathBuf,
    first: AttachFrame,
    second: AttachFrame,
) -> Res<oneshot::Receiver<String>> {
    let listener = UnixListener::bind(&sock)?;
    let (seen_tx, seen_rx) = oneshot::channel();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else { return };
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        let mut line = String::new();
        if reader.read_line(&mut line).await.is_err() {
            return;
        }
        let Ok(mut ok) = sanctuary_wire::to_go_json(&Response { code: "ok".to_owned(), ..Response::default() }) else { return };
        ok.push('\n');
        let Ok(mut one) = sanctuary_wire::to_go_json(&first) else { return };
        one.push('\n');
        let Ok(mut two) = sanctuary_wire::to_go_json(&second) else { return };
        two.push('\n');
        let mid = one.len() / 2;
        let _ = w.write_all(ok.as_bytes()).await;
        let _ = w.write_all(&one.as_bytes()[..mid]).await;
        let _ = w.flush().await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = w.write_all(&one.as_bytes()[mid..]).await;
        let _ = w.write_all(two.as_bytes()).await;
        let _ = w.flush().await;
        let mut input = String::new();
        let _ = reader.read_line(&mut input).await;
        let _ = seen_tx.send(input);
        tokio::time::sleep(Duration::from_secs(2)).await;
    });
    Ok(seen_rx)
}

/// Polls `recv_frame` with a 20 ms timeout so most calls are cancelled while
/// only half of a frame has arrived.
async fn recv_with_cancellations(
    reader: &mut sanctuary_transport::AttachClientReader,
    cancelled: &mut usize,
) -> Res<AttachFrame> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(20), reader.recv_frame()).await {
            Ok(Ok(Some(f))) => return Ok(f),
            Ok(Ok(None)) => return Err("stream ended".into()),
            Ok(Err(e)) => return Err(Box::new(e)),
            Err(_) => *cancelled += 1,
        }
    }
    Err("no frame".into())
}

// Claim: `recv_frame` on the split reader is cancel-safe: with a frame split
// across two writes 400 ms apart and every pending `recv_frame` cancelled by
// a 20 ms timeout (many cancellations land mid-frame), the frame still
// decodes intact and the next frame follows in order. The split writer
// independently delivers an input frame to the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn split_reader_is_cancel_safe() -> TestResult {
    let home = tmp_home()?;
    let sock = home.path().join("attach.sock");
    let payload = vec![b'x'; 3000];
    let seen = fake_attach_host(sock.clone(), frame("output", &payload), frame("exit", b"")).await?;
    let client = ControlClient::unix(&sock, Duration::from_secs(3));
    let (resp, stream) = client.attach_stream("split", 24, 80).await?;
    assert_eq!(resp.code, "ok");
    let (mut writer, mut reader) = stream.into_split();
    let mut cancelled = 0usize;
    let got = recv_with_cancellations(&mut reader, &mut cancelled).await?;
    assert!(cancelled >= 5, "test did not exercise mid-frame cancellation ({cancelled})");
    assert_eq!(got.kind, "output");
    assert_eq!(&got.data[..], payload.as_slice());
    let next = recv_with_cancellations(&mut reader, &mut cancelled).await?;
    assert_eq!(next.kind, "exit");
    writer.send_frame(&frame("input", b"hi")).await?;
    let line = tokio::time::timeout(Duration::from_secs(3), seen).await??;
    let echoed: AttachFrame = serde_json::from_str(&line)?;
    assert_eq!(echoed, frame("input", b"hi"));
    Ok(())
}

// Claim: the unsplit `AttachClientStream::recv_frame` has the same
// cancel-safety (the existing attach tests poll it under a timeout).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsplit_stream_is_cancel_safe() -> TestResult {
    let home = tmp_home()?;
    let sock = home.path().join("attach.sock");
    let payload = vec![b'y'; 2048];
    let _seen = fake_attach_host(sock.clone(), frame("output", &payload), frame("exit", b"")).await?;
    let client = ControlClient::unix(&sock, Duration::from_secs(3));
    let (_, mut stream) = client.attach_stream("split", 24, 80).await?;
    let mut cancelled = 0usize;
    let deadline = Instant::now() + Duration::from_secs(5);
    let got = loop {
        if Instant::now() > deadline {
            return Err("no frame".into());
        }
        match tokio::time::timeout(Duration::from_millis(20), stream.recv_frame()).await {
            Ok(r) => break r?.ok_or("stream ended")?,
            Err(_) => cancelled += 1,
        }
    };
    assert!(cancelled >= 5);
    assert_eq!(&got.data[..], payload.as_slice());
    Ok(())
}
