//! Read-deadline tests: an upstream that accepts the connection but never
//! sends a response byte must not make the client wait forever.
//!
//! Before the fix, `relay` used a blind `copy_bidirectional` with no timer,
//! so a hung upstream hung the client connection indefinitely.

mod common;

use proxy_mambo::proxy::relay;
use proxy_mambo::types::{Client, Config, LoadBalancingAlgorithm, Route, Upstream, UpstreamPool};
use std::net::SocketAddr;
use std::sync::{Arc, atomic::AtomicUsize};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// A listener that accepts connections and then goes silent: it never
/// reads, writes, or closes. The canonical "hung upstream".
async fn silent_upstream() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    // Grab the address BEFORE `listener` moves into the task below.
    let addr = listener.local_addr().unwrap();
    let holder = tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            // Hold the socket open forever. Dropping `sock` would send a FIN
            // and close the connection — exactly what we do NOT want here.
            //
            // Note the binding is `_held`, NOT `_`: a bare `let _ = sock;`
            // drops the value immediately (the idiomatic "drop now"), while
            // `_held` keeps it alive until the end of this never-ending block.
            tokio::spawn(async move {
                let _held = sock;
                std::future::pending::<()>().await;
            });
        }
    });
    (addr, holder)
}

/// A config mirroring `test_config()`, but with a single upstream at the
/// dynamic `addr` and a short read deadline so the test runs in seconds.
fn config_for(addr: String) -> Config {
    let mut config = Config::default();
    config.new_upstream_pools(vec![UpstreamPool {
        id: "api".to_string(),
        algorithm: LoadBalancingAlgorithm::RoundRobin {
            current_index: Arc::new(AtomicUsize::new(0)),
        },
        upstreams: vec![Upstream {
            id: "api-1".to_string(),
            addr,
        }],
    }]);
    config.set_routes(vec![Route {
        path: "/".to_string(),
        pool_id: "api".to_string(),
    }]);
    config.set_read_timeout(2);
    config
}

/// Drive one request through a real proxy listener, the way `main.rs` does.
/// Returns the raw response bytes the client saw.
async fn round_trip(config: Arc<Config>, request: &[u8]) -> String {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy.local_addr().unwrap();

    let relay_task = tokio::spawn(async move {
        let (stream, _) = proxy.accept().await.unwrap();
        let peer = stream.peer_addr().unwrap();
        let _ = relay(stream, &Client { peer_addr: peer }, config).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    client.write_all(request).await.unwrap();

    // The proxy closes the connection after the response (or error), so
    // reading to EOF is the natural way to delimit the response.
    let mut response = Vec::new();
    // Cap the wait so a regression hangs visibly (10 s) instead of forever.
    tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut response))
        .await
        .expect("client got no response at all — the proxy hung")
        .unwrap();

    // Half-close our side so the proxy's client->upstream pump sees EOF
    // and `relay` can return.
    let _ = client.shutdown().await;

    let _ = relay_task.await;
    String::from_utf8_lossy(&response).into_owned()
}

/// Read one line at a time until the blank line that terminates headers,
/// returning everything consumed (including the final blank line).
/// Tokio's `read_until` takes a single byte, not a sequence, so "\r\n\r\n"
/// has to be found line by line.
async fn read_headers<T>(reader: &mut T) -> Vec<u8>
where
    T: AsyncBufReadExt + Unpin,
{
    let mut all = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = reader.read_until(b'\n', &mut line).await.unwrap();
        all.extend_from_slice(&line);
        if n == 2 {
            // A blank line is just "\r\n": the header block is complete.
            break;
        }
    }
    all
}

const GET: &[u8] = b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n";

#[tokio::test]
async fn silent_upstream_yields_504() {
    let (upstream_addr, _holder) = silent_upstream().await;
    let config = Arc::new(config_for(upstream_addr.to_string()));

    let started = Instant::now();
    let got = round_trip(config, GET).await;
    let elapsed = started.elapsed();

    assert!(
        got.starts_with("HTTP/1.1 504"),
        "expected 504 Gateway Timeout, got: {got:?}"
    );
    // The 504 must actually come from the deadline, not an immediate error:
    // it can't arrive before the 2 s read deadline has fired.
    assert!(
        elapsed >= Duration::from_millis(1500),
        "504 arrived in {elapsed:?} — too fast to be the read deadline"
    );
    assert!(
        elapsed <= Duration::from_secs(6),
        "504 took {elapsed:?} — deadline not honored"
    );
}

#[tokio::test]
async fn healthy_upstream_is_not_killed() {
    // Upstream that answers normally and then closes the connection.
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap().to_string();
    let responder = tokio::spawn(async move {
        let (sock, _) = upstream.accept().await.unwrap();
        // Split: the read half gets a BufReader (for `read_until`),
        // the write half stays raw.
        let (read_half, mut write_half) = sock.into_split();
        let mut reader = BufReader::new(read_half);
        let _ = read_headers(&mut reader).await;
        let _ = write_half
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
            .await;
        // Dropping the halves here closes the upstream side -> EOF.
    });

    let config = Arc::new(config_for(upstream_addr));
    let got = round_trip(config, GET).await;

    assert!(
        got.starts_with("HTTP/1.1 200 OK"),
        "expected 200 OK from the healthy upstream, got: {got:?}"
    );
    assert!(got.ends_with("OK"), "response body missing: {got:?}");

    let _ = responder.await;
}
