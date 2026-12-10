//! End-to-end shaping checks over a real loopback TCP target.
//!
//! These tests measure wall time, so they use a multi-thread runtime and real
//! sleeps. The whole file stays under ~15 s.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

use edm::proxy::bucket::SharedBucket;
use edm::proxy::listener::{start, ProxyConfig, ProxyHandle};
use edm::proxy::tunnel::basic_authorization;

const TWO_MIB: usize = 2 * 1024 * 1024;
const ONE_MIB: usize = 1024 * 1024;

/// Target server that streams `bytes` to every accepted connection, as fast
/// as the socket accepts them.
async fn spawn_target(bytes: usize) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind target");
    let addr = listener.local_addr().expect("target addr");
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let chunk = vec![0x5au8; 64 * 1024];
                let mut sent = 0usize;
                while sent < bytes {
                    let take = chunk.len().min(bytes - sent);
                    if stream.write_all(&chunk[..take]).await.is_err() {
                        break;
                    }
                    sent += take;
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

struct Harness {
    handle: ProxyHandle,
    token: String,
    bucket: Arc<SharedBucket>,
}

impl Harness {
    fn addr(&self) -> SocketAddr {
        self.handle.addr
    }

    fn auth(&self) -> String {
        basic_authorization(&format!("edm:{}", self.token))
    }
}

async fn harness(rate: u64) -> Harness {
    let bucket = Arc::new(SharedBucket::new(rate));
    let handle = start(Arc::clone(&bucket), ProxyConfig::default())
        .await
        .expect("proxy starts");
    let url = handle.url_with_credentials.clone();
    let rest = url.strip_prefix("http://").expect("scheme");
    let (credentials, _) = rest.rsplit_once('@').expect("credentials");
    let (user, token) = credentials.split_once(':').expect("user:token");
    assert_eq!(user, "edm");
    Harness {
        handle,
        token: token.to_string(),
        bucket,
    }
}

async fn read_head(stream: &mut TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let read = stream.read(&mut byte).await.expect("read head");
        assert!(read == 1, "connection closed inside response head");
        buffer.push(byte[0]);
        if buffer.ends_with(b"\r\n\r\n") {
            break;
        }
        assert!(buffer.len() < 16 * 1024, "response head too long");
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

async fn connect_through(harness: &Harness, target: SocketAddr) -> (TcpStream, String) {
    let authority = target.to_string();
    let mut stream = TcpStream::connect(harness.addr())
        .await
        .expect("connect proxy");
    let request = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Authorization: {}\r\n\r\n",
        harness.auth()
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write CONNECT");
    let head = read_head(&mut stream).await;
    (stream, head)
}

/// Full `bytes` download through the relay; returns the time spent receiving.
async fn download(harness: &Harness, target: SocketAddr, bytes: usize) -> Duration {
    let (mut stream, head) = connect_through(harness, target).await;
    assert!(
        head.starts_with("HTTP/1.1 200"),
        "expected 200 Connection Established, got {head:?}"
    );
    let start = Instant::now();
    let mut received = 0usize;
    let mut buffer = vec![0u8; 16 * 1024];
    while received < bytes {
        let read = stream.read(&mut buffer).await.expect("read body");
        assert!(
            read > 0,
            "target closed after {received} of {bytes} bytes"
        );
        received += read;
    }
    start.elapsed()
}

async fn wait_for_down(harness: &Harness, expected: u64) {
    for _ in 0..200 {
        if harness.handle.counters().bytes_down() == expected {
            return;
        }
        sleep(Duration::from_millis(5)).await;
    }
    panic!(
        "bytes_down() = {}, expected {expected}",
        harness.handle.counters().bytes_down()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_mib_per_second_shapes_two_mib() {
    let target = spawn_target(TWO_MIB).await;
    let harness = harness(1_000_000).await;

    let elapsed = download(&harness, target, TWO_MIB).await;
    eprintln!(
        "throttle: 2 MiB at 1 MB/s took {:.3} s",
        elapsed.as_secs_f64()
    );
    assert!(
        elapsed >= Duration::from_millis(1800) && elapsed <= Duration::from_millis(2600),
        "2 MiB at 1 MB/s took {elapsed:?}, expected 1.8-2.6 s"
    );
    wait_for_down(&harness, TWO_MIB as u64).await;
    harness.handle.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unlimited_is_fast_and_counts_every_byte() {
    let target = spawn_target(TWO_MIB).await;
    let harness = harness(0).await;

    let elapsed = download(&harness, target, TWO_MIB).await;
    eprintln!("unlimited: 2 MiB took {:.3} s", elapsed.as_secs_f64());
    assert!(
        elapsed < Duration::from_millis(300),
        "unlimited 2 MiB took {elapsed:?}, expected < 300 ms"
    );
    wait_for_down(&harness, TWO_MIB as u64).await;
    assert_eq!(harness.handle.counters().bytes_down(), TWO_MIB as u64);
    harness.handle.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_missing_and_wrong_credentials() {
    let harness = harness(0).await;
    let target = spawn_target(16).await;
    let authority = target.to_string();

    let mut missing = TcpStream::connect(harness.addr()).await.unwrap();
    missing
        .write_all(format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let head = read_head(&mut missing).await;
    assert!(
        head.starts_with("HTTP/1.1 407"),
        "missing auth must be 407, got {head:?}"
    );
    assert!(
        head.to_ascii_lowercase().contains("proxy-authenticate"),
        "407 must advertise Proxy-Authenticate, got {head:?}"
    );

    let mut wrong = TcpStream::connect(harness.addr()).await.unwrap();
    let wrong_auth = basic_authorization("edm:not-the-token");
    wrong
        .write_all(
            format!(
                "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Authorization: {wrong_auth}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let head = read_head(&mut wrong).await;
    assert!(
        head.starts_with("HTTP/1.1 407"),
        "wrong auth must be 407, got {head:?}"
    );

    harness.handle.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_connect_method_is_not_implemented() {
    let harness = harness(0).await;
    let mut stream = TcpStream::connect(harness.addr()).await.unwrap();
    stream
        .write_all(b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n")
        .await
        .unwrap();
    let head = read_head(&mut stream).await;
    assert!(
        head.starts_with("HTTP/1.1 501"),
        "plain GET must be 501, got {head:?}"
    );
    harness.handle.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_clients_share_one_limit() {
    let target = spawn_target(ONE_MIB).await;
    let harness = harness(1_000_000).await;

    let started = Instant::now();
    let (first, second) = tokio::join!(
        download(&harness, target, ONE_MIB),
        download(&harness, target, ONE_MIB)
    );
    let elapsed = started.elapsed();
    let combined = (TWO_MIB as f64) / elapsed.as_secs_f64();
    eprintln!(
        "concurrent: 2 x 1 MiB took {:.3} s ({combined:.0} B/s combined)",
        elapsed.as_secs_f64()
    );
    assert!(
        first > Duration::from_millis(100) && second > Duration::from_millis(100),
        "both clients must be shaped: {first:?} and {second:?}"
    );
    assert!(
        combined <= 1_250_000.0,
        "combined {combined:.0} B/s exceeds the shared 1 MB/s limit"
    );
    assert!(
        elapsed >= Duration::from_millis(1700),
        "two 1 MiB clients finished in {elapsed:?}, limit not shared"
    );
    wait_for_down(&harness, TWO_MIB as u64).await;
    harness.handle.shutdown();
}

/// Gate pause: the relay must stop reading upstream and writing downstream.
/// One grant (16 KiB) may already be in flight; the window below settles that
/// before measuring, so any later byte is a gate failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_gate_freezes_bytes_and_resumes() {
    let target = spawn_target(TWO_MIB).await;
    let harness = harness(1_000_000).await;
    let (mut stream, head) = connect_through(&harness, target).await;
    assert!(
        head.starts_with("HTTP/1.1 200"),
        "expected 200 Connection Established, got {head:?}"
    );

    let counters = harness.handle.counters();
    let reader = tokio::spawn(async move {
        let mut buffer = vec![0u8; 16 * 1024];
        let mut received = 0usize;
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => received += read,
            }
        }
        received
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while counters.bytes_down() < 64 * 1024 {
        assert!(Instant::now() < deadline, "download never started");
        sleep(Duration::from_millis(5)).await;
    }

    harness.bucket.pause();
    // Let an already-granted 16 KiB write land before the measurement window.
    sleep(Duration::from_millis(20)).await;
    let before = counters.bytes_down();
    sleep(Duration::from_millis(300)).await;
    let after = counters.bytes_down();

    let advanced = after.saturating_sub(before);
    assert!(
        advanced <= 8 * 1024,
        "relay advanced {advanced} bytes while paused"
    );
    assert!(harness.bucket.is_paused());
    assert!(
        harness.bucket.tokens_available() <= harness.bucket.capacity(),
        "tokens accumulated beyond capacity while paused"
    );

    harness.bucket.resume();
    let resume_deadline = Instant::now() + Duration::from_secs(2);
    while counters.bytes_down() < after + 64 * 1024 {
        assert!(
            Instant::now() < resume_deadline,
            "throughput did not resume after the gate opened"
        );
        sleep(Duration::from_millis(5)).await;
    }

    harness.handle.shutdown();
    let received = reader.await.expect("reader task");
    assert!(received > 0, "client received nothing");
}
