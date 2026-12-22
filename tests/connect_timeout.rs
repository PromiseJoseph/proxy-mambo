//! TASK 2.1 — upstream connection timeout.
//!
//! Run this file's tests with:
//!     cargo test --test connect_timeout
//!
//! These tests pin the behavior of `connect_to_upstream`:
//!   1. A connect that the network never answers must be cut off by a
//!      timeout (not left to the OS default of ~30-75 seconds) and must
//!      be reported as `ProxyError::ConnectTimeout`.
//!   2. A connection that is instantly REFUSED is a different failure
//!      (upstream is down, not hung) and must NOT be reported as a timeout.
//!
//! Both facts matter for the failover task that comes later: the caller
//! needs to tell "hung" apart from "dead".

use proxy_mambo::error::ProxyError;
use proxy_mambo::proxy::connect_to_upstream;
use std::time::Duration;

/// 10.255.255.0/24 is TEST-NET-2 (RFC 5737): addresses that must not be
/// routed. A TCP SYN sent here goes out and simply gets no answer — no
/// RST, no accept. A perfect black hole for a connect-timeout test.
const BLACK_HOLE: &str = "10.255.255.1:81";

#[tokio::test]
async fn connect_to_unreachable_upstream_times_out() {
    let started = std::time::Instant::now();
    let result = connect_to_upstream(BLACK_HOLE, Duration::from_millis(50)).await;
    let elapsed = started.elapsed();

    match result {
        Err(ProxyError::ConnectTimeout(_)) => {
            assert!(
                elapsed >= Duration::from_millis(40),
                "returned before the timeout could have fired ({elapsed:?})"
            );
            assert!(
                elapsed < Duration::from_secs(2),
                "timeout did not fire promptly ({elapsed:?}) — is the connect actually wrapped?"
            );
        }
        other => panic!("expected ProxyError::ConnectTimeout, got: {other:?}"),
    }
}

#[tokio::test]
async fn refused_connection_is_not_a_timeout() {
    // Bind a listener just to grab a free port, then drop it: connecting
    // to that port now gets an instant RST (connection refused).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let result = connect_to_upstream(&addr.to_string(), Duration::from_millis(500)).await;

    match result {
        Err(ProxyError::ConnectTimeout(_)) => {
            panic!("a refused connection must not be reported as a timeout")
        }
        Err(_) => {} // any OTHER error is the right bucket
        Ok(_) => panic!("connecting to a closed port must not succeed"),
    }
}
