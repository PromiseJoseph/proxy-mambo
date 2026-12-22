//! Header-validation tests: a client must not be able to smuggle control
//! characters into a forwarded header line.
//!
//! HTTP headers are framed by CRLF. The proxy splits the raw header block
//! on `\n` and reassembles each line with a fresh `\r\n`, so a raw `\r`
//! inside a *value* would be reinterpreted as a line break by the upstream
//! and forge a new header line (header injection / request smuggling).

mod common;

use common::{test_client, test_config};
use proxy_mambo::error::ProxyError;
use proxy_mambo::request::{contains_forbidden_bytes, update_request_headers};

// ---- The byte-level rule ----

#[test]
fn embedded_carriage_return_is_forbidden() {
    // A client trying to smuggle a second header line into the
    // upstream request via an embedded CR.
    assert!(contains_forbidden_bytes(b"Host: evil\rX-Injected: 1"));
}

#[test]
fn normal_header_lines_are_allowed() {
    assert!(!contains_forbidden_bytes(b"Host: example.com:8080"));
    // Tab is the only control character allowed inside a header line.
    assert!(!contains_forbidden_bytes(b"User-Agent: test agent\t1.0"));
}

// ---- End-to-end through the header rewrite pipeline ----

#[tokio::test]
async fn request_with_forged_header_line_is_rejected() {
    let config = test_config();
    let client = test_client();

    // The `User-Agent` value contains a raw `\r`, which would become a
    // new header line (`X-Injected: 1`) once forwarded to the upstream.
    let raw = b"GET / HTTP/1.1\r\nHost: example.com\r\nUser-Agent: evil\rX-Injected: 1\r\n\r\n";

    let result = update_request_headers(raw, &client, &config).await;
    assert!(matches!(result, Err(ProxyError::BadRequest(_))));
}

#[tokio::test]
async fn empty_host_value_is_rejected() {
    let config = test_config();
    let client = test_client();

    let raw = b"GET / HTTP/1.1\r\nHost:\r\n\r\n";

    let result = update_request_headers(raw, &client, &config).await;
    assert!(matches!(result, Err(ProxyError::BadRequest(_))));
}
