//! Happy-path tests: a valid request gets its headers rewritten exactly
//! as documented (Host replaced, X-Forwarded-Host / X-Forwarded-For added).

mod common;

use common::{test_client, test_config};
use proxy_mambo::request::update_request_headers;

#[tokio::test]
async fn valid_request_gets_host_rewritten_and_forwarded_headers() {
    let config = test_config();
    let client = test_client();

    let raw = b"GET / HTTP/1.1\r\nHost: example.com\r\nUser-Agent: test\r\n\r\n";

    let (rewritten, upstream_addr) = update_request_headers(raw, &client, &config)
        .await
        .expect("request should be valid");

    // `/` routes to the guest pool; round-robin starts at the first upstream.
    assert_eq!(upstream_addr, "127.0.0.1:8001");
    assert_eq!(
        rewritten,
        b"GET / HTTP/1.1\r\n\
         Host: 127.0.0.1:8001\r\n\
         User-Agent: test\r\n\
         X-Forwarded-Host: example.com\r\n\
         X-Forwarded-For: 127.0.0.1\r\n\
         \r\n"
    );
}
