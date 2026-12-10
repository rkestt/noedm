//! CONNECT request parsing and listener accept loop.
//!
//! The listener binds `127.0.0.1:0`, generates a per-run random token and
//! accepts only `CONNECT` requests carrying `Proxy-Authorization: Basic
//! edm:<token>`. It never reads the environment itself: a caller builds
//! [`ProxyConfig`], optionally through [`ProxyConfig::from_env`].

use std::collections::HashMap;
use std::io::Read as _;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinHandle;

use crate::error::{EdmError, Result};
use crate::proxy::bucket::{RefillHandle, SharedBucket, DEFAULT_REFILL_INTERVAL};
use crate::proxy::tunnel::{
    basic_authorization, connect_target, tunnel_streams, Target, TunnelCounters,
};

pub use crate::proxy::tunnel::UrlParts;

/// Largest CONNECT request head accepted, in bytes.
const MAX_HEADER_BYTES: usize = 8 * 1024;

/// How long a client may take to send its CONNECT head before the relay
/// drops the connection.
const CONNECT_HEAD_TIMEOUT: Duration = Duration::from_secs(5);

/// Default idle timeout for an established tunnel.
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Default number of simultaneously open tunnels.
const DEFAULT_MAX_CONNECTIONS: usize = 64;

/// Configuration of the local relay; built by the caller so the proxy core
/// never reads the process environment.
#[derive(Debug, Clone)]
pub struct ProxyConfig {
    /// Upstream proxy inherited from the parent environment, if any.
    pub upstream: Option<UrlParts>,
    /// A tunnel with no traffic in either direction for this long is closed.
    pub idle_timeout: Duration,
    /// Upper bound on simultaneously open tunnels.
    pub max_connections: usize,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            upstream: None,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            max_connections: DEFAULT_MAX_CONNECTIONS,
        }
    }
}

impl ProxyConfig {
    /// Build a config from a captured environment, chaining through the first
    /// usable proxy URL. `HashMap` keeps the helper pure and testable.
    pub fn from_env(env: &HashMap<String, String>) -> Self {
        let mut config = Self::default();
        for key in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            let Some(raw) = env.get(key) else { continue };
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            match UrlParts::parse(raw) {
                Some(parts) => {
                    log::info!("proxy: chaining through upstream {}:{}", parts.host, parts.port);
                    config.upstream = Some(parts);
                    break;
                }
                None => log::warn!("proxy: ignoring unusable value in {key}"),
            }
        }
        config
    }
}

/// Running relay. Dropping it (or calling [`ProxyHandle::shutdown`]) stops the
/// accept loop, aborts open tunnels and stops the bucket refill task.
pub struct ProxyHandle {
    /// Bound loopback address (`127.0.0.1:<ephemeral>`).
    pub addr: SocketAddr,
    /// `http://edm:<token>@127.0.0.1:<port>` for the child's proxy variables.
    pub url_with_credentials: String,
    shutdown: watch::Sender<bool>,
    accept_task: Mutex<Option<JoinHandle<()>>>,
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
    refiller: Mutex<Option<RefillHandle>>,
    counters: Arc<TunnelCounters>,
}

impl ProxyHandle {
    /// Exact tunnel counters shared with every connection of this relay.
    pub fn counters(&self) -> Arc<TunnelCounters> {
        Arc::clone(&self.counters)
    }

    /// Stop the listener, abort open tunnels and the refill task. Idempotent.
    pub fn shutdown(&self) {
        let _ = self.shutdown.send(true);
        if let Some(task) = lock(&self.accept_task).take() {
            task.abort();
        }
        for task in lock(&self.connections).drain(..) {
            task.abort();
        }
        if let Some(refiller) = lock(&self.refiller).take() {
            refiller.abort();
        }
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Bind `127.0.0.1:0`, generate the per-run token and start accepting.
pub async fn start(bucket: Arc<SharedBucket>, config: ProxyConfig) -> Result<ProxyHandle> {
    let token = random_token()?;
    let expected_auth: Arc<str> = Arc::from(basic_authorization(&format!("edm:{token}")));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let refiller = bucket.spawn_refiller(DEFAULT_REFILL_INTERVAL);
    let counters = Arc::new(TunnelCounters::new());
    let connections: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let accept_task = tokio::spawn(accept_loop(
        listener,
        bucket,
        config,
        expected_auth,
        Arc::clone(&counters),
        Arc::clone(&connections),
        shutdown_rx,
    ));

    Ok(ProxyHandle {
        addr,
        url_with_credentials: format!("http://edm:{token}@{addr}"),
        shutdown: shutdown_tx,
        accept_task: Mutex::new(Some(accept_task)),
        connections,
        refiller: Mutex::new(Some(refiller)),
        counters,
    })
}

async fn accept_loop(
    listener: TcpListener,
    bucket: Arc<SharedBucket>,
    config: ProxyConfig,
    expected_auth: Arc<str>,
    counters: Arc<TunnelCounters>,
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
    mut shutdown: watch::Receiver<bool>,
) {
    let limit = config.max_connections.max(1);
    let semaphore = Arc::new(Semaphore::new(limit));

    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let (stream, peer) = match accepted {
                    Ok(accepted) => accepted,
                    Err(err) => {
                        log::warn!("proxy: accept failed: {err}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let permit = match Arc::clone(&semaphore).try_acquire_owned() {
                    Ok(permit) => permit,
                    Err(_) => {
                        log::warn!("proxy: rejecting {peer}: {limit} tunnels already open");
                        continue;
                    }
                };
                let bucket = Arc::clone(&bucket);
                let counters = Arc::clone(&counters);
                let expected_auth = Arc::clone(&expected_auth);
                let upstream = config.upstream.clone();
                let idle_timeout = config.idle_timeout;
                let task = tokio::spawn(async move {
                    let _permit = permit;
                    handle_connection(stream, upstream, idle_timeout, &expected_auth, bucket, counters).await;
                });
                let mut open = lock(&connections);
                open.retain(|task| !task.is_finished());
                open.push(task);
            }
        }
    }
}

async fn handle_connection(
    mut client: TcpStream,
    upstream: Option<UrlParts>,
    idle_timeout: Duration,
    expected_auth: &str,
    bucket: Arc<SharedBucket>,
    counters: Arc<TunnelCounters>,
) {
    let _guard = counters.enter();
    let peer = client
        .peer_addr()
        .map(|addr| addr.to_string())
        .unwrap_or_else(|_| "unknown".into());
    log::debug!("proxy: CONNECT client {peer}");
    let _ = client.set_nodelay(true);

    let (head, prelude) = match read_head(&mut client).await {
        Ok(head) => head,
        Err(err) => {
            log::debug!("proxy: {peer}: malformed request: {err}");
            respond(&mut client, "400 Bad Request", "").await;
            return;
        }
    };
    let head = String::from_utf8_lossy(&head).into_owned();
    let request_line = head.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target_raw = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if method.is_empty() || target_raw.is_empty() || !version.starts_with("HTTP/") {
        respond(&mut client, "400 Bad Request", "").await;
        return;
    }
    if !method.eq_ignore_ascii_case("CONNECT") {
        log::debug!("proxy: {peer}: rejecting {method}");
        respond(&mut client, "501 Not Implemented", "").await;
        return;
    }
    if !authorized(&head, expected_auth) {
        log::debug!("proxy: {peer}: bad or missing proxy credentials");
        respond(
            &mut client,
            "407 Proxy Authentication Required",
            "Proxy-Authenticate: Basic realm=\"edm\"\r\n",
        )
        .await;
        return;
    }
    let target = match Target::parse(target_raw) {
        Some(target) => target,
        None => {
            log::debug!("proxy: {peer}: malformed target {target_raw:?}");
            respond(&mut client, "400 Bad Request", "").await;
            return;
        }
    };

    let server = match connect_target(&target, upstream.as_ref()).await {
        Ok(server) => server,
        Err(err) => {
            log::warn!("proxy: {peer}: cannot reach {}: {err}", target.authority());
            respond(&mut client, "502 Bad Gateway", "").await;
            return;
        }
    };

    if let Err(err) = client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
    {
        log::debug!("proxy: {peer}: client gone before 200: {err}");
        return;
    }
    log::debug!("proxy: {peer}: tunnelling to {}", target.authority());
    if let Err(err) =
        tunnel_streams(client, server, prelude, bucket, counters, idle_timeout).await
    {
        log::debug!("proxy: {peer}: tunnel to {} ended: {err}", target.authority());
    }
}

/// Read the request head, returning it without the final CRLFCRLF plus any
/// bytes the client already sent past it.
async fn read_head(stream: &mut TcpStream) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    read_head_with_timeout(stream, CONNECT_HEAD_TIMEOUT).await
}

async fn read_head_with_timeout(
    stream: &mut TcpStream,
    timeout: Duration,
) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    match tokio::time::timeout(timeout, read_head_inner(stream)).await {
        Ok(result) => result,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out reading request head",
        )),
    }
}

async fn read_head_inner(stream: &mut TcpStream) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buffer = vec![0u8; MAX_HEADER_BYTES];
    let mut used = 0usize;
    loop {
        if used == buffer.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request head too large",
            ));
        }
        let read = stream.read(&mut buffer[used..]).await?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "client closed before request head",
            ));
        }
        used += read;
        if let Some(position) = buffer[..used]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        {
            let end = position + 4;
            return Ok((buffer[..position].to_vec(), buffer[end..used].to_vec()));
        }
    }
}

fn authorized(head: &str, expected: &str) -> bool {
    for line in head.split("\r\n").skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("proxy-authorization") {
            return constant_time_eq(value.trim().as_bytes(), expected.as_bytes());
        }
    }
    false
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

async fn respond(stream: &mut TcpStream, status: &str, extra_headers: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n{extra_headers}\r\n"
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// 16 random bytes from the OS CSPRNG, hex encoded. Refuses to start rather
/// than fall back to a predictable token.
fn random_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    let mut source = std::fs::File::open("/dev/urandom").map_err(|err| {
        EdmError::Other(format!("no OS randomness available (/dev/urandom): {err}"))
    })?;
    source.read_exact(&mut bytes).map_err(|err| {
        EdmError::Other(format!("cannot read OS randomness (/dev/urandom): {err}"))
    })?;
    Ok(hex::encode(bytes))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn reads_upstream_from_environment() {
        let config = ProxyConfig::from_env(&env(&[
            ("NO_PROXY", "localhost"),
            ("HTTPS_PROXY", "http://corp:secret@proxy.corp:3128"),
        ]));
        let upstream = config.upstream.expect("upstream parsed");
        assert_eq!(upstream.host, "proxy.corp");
        assert_eq!(upstream.port, 3128);
        assert_eq!(upstream.username.as_deref(), Some("corp"));
    }

    #[test]
    fn empty_or_invalid_proxy_values_are_ignored() {
        assert!(ProxyConfig::from_env(&env(&[("HTTPS_PROXY", "")]))
            .upstream
            .is_none());
        assert!(ProxyConfig::from_env(&env(&[("ALL_PROXY", "socks5://x:1")]))
            .upstream
            .is_none());
    }

    #[test]
    fn accepts_matching_basic_credentials() {
        let expected = basic_authorization("edm:deadbeef");
        let head = format!("CONNECT example.com:443 HTTP/1.1\r\nProxy-Authorization: {expected}");
        assert!(authorized(&head, &expected));
        let lowercase = format!(
            "CONNECT example.com:443 HTTP/1.1\r\nproxy-authorization:   {expected}  "
        );
        assert!(authorized(&lowercase, &expected));
    }

    #[test]
    fn rejects_missing_or_wrong_credentials() {
        let expected = basic_authorization("edm:deadbeef");
        let missing = "CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443";
        assert!(!authorized(missing, &expected));
        let wrong = basic_authorization("edm:other");
        let head = format!("CONNECT example.com:443 HTTP/1.1\r\nProxy-Authorization: {wrong}");
        assert!(!authorized(&head, &expected));
    }

    #[tokio::test]
    async fn connect_head_read_times_out_on_a_silent_client() {
        use tokio::io::AsyncWriteExt as _;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let mut client = TcpStream::connect(addr).await.expect("connect");
        let (mut server, _) = listener.accept().await.expect("accept");
        // Partial head, then silence: the read must give up, not hang.
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\n")
            .await
            .expect("partial head");
        let started = std::time::Instant::now();
        let err = read_head_with_timeout(&mut server, Duration::from_millis(50))
            .await
            .expect_err("a silent client must time out");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn token_is_16_random_bytes_of_hex() {
        let token = random_token().expect("os randomness");
        assert_eq!(token.len(), 32);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(token, random_token().expect("os randomness"));
    }
}
