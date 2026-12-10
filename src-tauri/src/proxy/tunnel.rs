//! Bidirectional 16 KiB copy between client and upstream sockets.
//!
//! The client→server direction is never delayed; only server→client bytes pass
//! through the shared [`SharedBucket`]. Both directions count the bytes they
//! actually write, so counters are exact for what crossed the tunnel.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::error::{EdmError, Result};
use crate::proxy::bucket::SharedBucket;

/// Size of the copy buffer; matches the bucket's maximum grant.
pub const COPY_BUFFER: usize = 16 * 1024;

/// Cap on the headers a chained proxy may send before its CONNECT response.
const MAX_UPSTREAM_HEAD: usize = 8 * 1024;

/// `host:port` a CONNECT request addressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

impl Target {
    /// Parse `host:port` or `[ipv6]:port`; the port is mandatory.
    pub fn parse(raw: &str) -> Option<Self> {
        let (host, port) = split_host_port(raw, None)?;
        Some(Self { host, port })
    }

    /// `authority` form used in a CONNECT request line (`[v6]:port` kept).
    pub fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// Parsed upstream proxy URL (`http://[user:pass@]host:port`).
///
/// Credentials are kept verbatim; percent-decoding is out of scope for Phase 1
/// and would need an extra dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl UrlParts {
    /// Parse an `http://` or `https://` proxy URL; paths are ignored.
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let rest = raw
            .strip_prefix("http://")
            .or_else(|| raw.strip_prefix("https://"))
            .or_else(|| raw.strip_prefix("HTTP://"))
            .or_else(|| raw.strip_prefix("HTTPS://"))?;
        let authority = rest.split('/').next()?;
        if authority.is_empty() {
            return None;
        }
        let (userinfo, host_port) = match authority.rsplit_once('@') {
            Some((userinfo, host_port)) => (Some(userinfo), host_port),
            None => (None, authority),
        };
        let (host, port) = split_host_port(host_port, Some(80))?;
        let (username, password) = match userinfo {
            Some(userinfo) if !userinfo.is_empty() => match userinfo.split_once(':') {
                Some((user, pass)) => (Some(user.to_string()), Some(pass.to_string())),
                None => (Some(userinfo.to_string()), None),
            },
            _ => (None, None),
        };
        Some(Self {
            host,
            port,
            username,
            password,
        })
    }

    /// `Proxy-Authorization: Basic ...` value when the URL carries a user.
    pub fn authorization(&self) -> Option<String> {
        self.username.as_ref().map(|user| {
            let password = self.password.as_deref().unwrap_or("");
            basic_authorization(&format!("{user}:{password}"))
        })
    }
}

/// Split `host:port` (or `[v6]:port`), using `default_port` when no port is
/// given. Rejects port 0, whitespace, control characters and overlong hosts.
pub(crate) fn split_host_port(raw: &str, default_port: Option<u16>) -> Option<(String, u16)> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 300 {
        return None;
    }
    let (host, port) = if let Some(rest) = raw.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            default_port?
        } else {
            after.strip_prefix(':')?.parse::<u16>().ok()?
        };
        (host.to_string(), port)
    } else {
        match raw.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), port.parse::<u16>().ok()?),
            None => (raw.to_string(), default_port?),
        }
    };
    if host.is_empty() || !host.chars().all(|c| !c.is_whitespace() && !c.is_control()) {
        return None;
    }
    if port == 0 {
        return None;
    }
    Some((host, port))
}

/// `Basic` credential value for `user:password` (RFC 4648 base64).
pub fn basic_authorization(credentials: &str) -> String {
    format!("Basic {}", base64_encode(credentials.as_bytes()))
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let bits = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(bits >> 18) as usize & 63] as char);
        out.push(TABLE[(bits >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(bits >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[bits as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Per-direction tunnel counters plus the number of live tunnels.
#[derive(Debug, Default)]
pub struct TunnelCounters {
    bytes_up: AtomicU64,
    bytes_down: AtomicU64,
    active: AtomicUsize,
}

impl TunnelCounters {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes forwarded client→server (never throttled).
    pub fn bytes_up(&self) -> u64 {
        self.bytes_up.load(Ordering::Relaxed)
    }

    /// Bytes forwarded server→client (throttled, exactly what was written).
    pub fn bytes_down(&self) -> u64 {
        self.bytes_down.load(Ordering::Relaxed)
    }

    /// Tunnels currently open, guarded by [`TunnelGuard`].
    pub fn active_tunnels(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    /// Increment the active counter; the guard decrements it on drop.
    pub fn enter(self: &Arc<Self>) -> TunnelGuard {
        self.active.fetch_add(1, Ordering::SeqCst);
        TunnelGuard {
            counters: Arc::clone(self),
        }
    }

    fn add_up(&self, bytes: usize) {
        self.bytes_up.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    fn add_down(&self, bytes: usize) {
        self.bytes_down.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

/// Keeps [`TunnelCounters::active_tunnels`] exact, including early returns.
#[derive(Debug)]
pub struct TunnelGuard {
    counters: Arc<TunnelCounters>,
}

impl Drop for TunnelGuard {
    fn drop(&mut self) {
        self.counters.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Tunnel `client` to `target` through `bucket`. Idle timeout is 300 s; the
/// listener uses [`tunnel_streams`] so it can apply its own configuration and
/// already-established upstream connection.
pub async fn tunnel(
    client: TcpStream,
    target: Target,
    bucket: Arc<SharedBucket>,
    counters: Arc<TunnelCounters>,
) -> Result<()> {
    let server = connect_target(&target, None).await?;
    tunnel_streams(
        client,
        server,
        Vec::new(),
        bucket,
        counters,
        Duration::from_secs(300),
    )
    .await
}

/// Connect to `target`, optionally tunnelling through an upstream proxy with a
/// `CONNECT` request and its credentials.
pub async fn connect_target(target: &Target, upstream: Option<&UrlParts>) -> Result<TcpStream> {
    match upstream {
        None => Ok(TcpStream::connect((target.host.as_str(), target.port)).await?),
        Some(proxy) => {
            let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port)).await?;
            let authority = target.authority();
            let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
            if let Some(auth) = proxy.authorization() {
                request.push_str("Proxy-Authorization: ");
                request.push_str(&auth);
                request.push_str("\r\n");
            }
            request.push_str("\r\n");
            stream.write_all(request.as_bytes()).await?;
            let head = read_upstream_head(&mut stream).await?;
            let status = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("");
            if status != "200" {
                return Err(EdmError::Other(format!(
                    "upstream proxy refused CONNECT (status {status})"
                )));
            }
            Ok(stream)
        }
    }
}

/// Copy `prelude` to `server`, then splice both directions.
///
/// `prelude` is the bytes the listener read past the CONNECT headers (an early
/// TLS ClientHello); they belong to the client→server direction.
pub async fn tunnel_streams(
    client: TcpStream,
    mut server: TcpStream,
    prelude: Vec<u8>,
    bucket: Arc<SharedBucket>,
    counters: Arc<TunnelCounters>,
    idle_timeout: Duration,
) -> Result<()> {
    if !prelude.is_empty() {
        server.write_all(&prelude).await?;
        counters.add_up(prelude.len());
    }
    let _ = client.set_nodelay(true);
    let _ = server.set_nodelay(true);

    let (mut client_r, mut client_w) = client.into_split();
    let (mut server_r, mut server_w) = server.into_split();

    let down_counters = Arc::clone(&counters);
    let down = async {
        let mut buf = vec![0u8; COPY_BUFFER];
        loop {
            // While the gate is closed, stop reading from upstream: nothing
            // may enter the tunnel, so the exact counters stay frozen.
            bucket.wait_until_open().await;
            let read = read_with_idle(&mut server_r, &mut buf, idle_timeout).await?;
            if read == 0 {
                break;
            }
            let mut offset = 0;
            while offset < read {
                let grant = bucket.acquire(read - offset).await;
                if grant == 0 {
                    return Err(EdmError::Other("bandwidth bucket closed".into()));
                }
                // Re-check after the grant: a pause that arrived while the
                // request was queued blocks the write, not just the read.
                bucket.wait_until_open().await;
                let end = offset + grant.min(read - offset);
                client_w.write_all(&buf[offset..end]).await?;
                down_counters.add_down(end - offset);
                offset = end;
            }
        }
        client_w.shutdown().await?;
        Ok::<(), EdmError>(())
    };

    let up_counters = Arc::clone(&counters);
    let up = async {
        let mut buf = vec![0u8; COPY_BUFFER];
        loop {
            let read = read_with_idle(&mut client_r, &mut buf, idle_timeout).await?;
            if read == 0 {
                break;
            }
            server_w.write_all(&buf[..read]).await?;
            up_counters.add_up(read);
        }
        server_w.shutdown().await?;
        Ok::<(), EdmError>(())
    };

    tokio::try_join!(down, up)?;
    Ok(())
}

async fn read_with_idle<R>(reader: &mut R, buf: &mut [u8], idle: Duration) -> Result<usize>
where
    R: AsyncRead + Unpin,
{
    if idle.is_zero() {
        return Ok(reader.read(buf).await?);
    }
    match timeout(idle, reader.read(buf)).await {
        Ok(read) => Ok(read?),
        Err(_) => Err(EdmError::Other("idle tunnel timeout".into())),
    }
}

async fn read_upstream_head(stream: &mut TcpStream) -> Result<String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        let read = stream.read(&mut byte).await?;
        if read == 0 {
            return Err(EdmError::Other(
                "upstream proxy closed before its CONNECT response".into(),
            ));
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
        if buf.len() > MAX_UPSTREAM_HEAD {
            return Err(EdmError::Other(
                "upstream proxy CONNECT response too large".into(),
            ));
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_and_port() {
        assert_eq!(
            Target::parse("cdn.example.com:443"),
            Some(Target {
                host: "cdn.example.com".into(),
                port: 443
            })
        );
        assert_eq!(Target::parse("127.0.0.1:8080").map(|t| t.port), Some(8080));
        assert_eq!(Target::parse("cdn.example.com"), None);
        assert_eq!(Target::parse("cdn.example.com:0"), None);
        assert_eq!(Target::parse(":443"), None);
        assert_eq!(Target::parse("bad host:443"), None);
    }

    #[test]
    fn parses_ipv6_target() {
        let target = Target::parse("[::1]:8443").expect("ipv6 target");
        assert_eq!(target.host, "::1");
        assert_eq!(target.port, 8443);
        assert_eq!(target.authority(), "[::1]:8443");
    }

    #[test]
    fn parses_upstream_url_with_credentials() {
        let parts = UrlParts::parse("http://user:secret@proxy.corp:3128").unwrap();
        assert_eq!(parts.host, "proxy.corp");
        assert_eq!(parts.port, 3128);
        assert_eq!(parts.username.as_deref(), Some("user"));
        assert_eq!(parts.password.as_deref(), Some("secret"));
        assert_eq!(
            parts.authorization().as_deref(),
            Some("Basic dXNlcjpzZWNyZXQ=")
        );

        let plain = UrlParts::parse("http://proxy.corp:8080/").unwrap();
        assert_eq!(plain.port, 8080);
        assert_eq!(plain.username, None);
        assert_eq!(plain.authorization(), None);

        assert_eq!(UrlParts::parse("socks5://proxy:1080"), None);
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"edm:abc"), "ZWRtOmFiYw==");
    }

    #[test]
    fn counts_are_per_direction() {
        let counters = Arc::new(TunnelCounters::new());
        let guard = counters.enter();
        assert_eq!(counters.active_tunnels(), 1);
        counters.add_up(10);
        counters.add_down(42);
        assert_eq!(counters.bytes_up(), 10);
        assert_eq!(counters.bytes_down(), 42);
        drop(guard);
        assert_eq!(counters.active_tunnels(), 0);
    }
}
