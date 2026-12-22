//! Routing tests: a query string must never break path matching.
//!
//! Before the fix, matching was done on the raw request target, so
//! `/api?x=1` 404'd because it is not equal to `/api` and does not start
//! with `/api/`.

mod common;

use common::test_config;
use proxy_mambo::request::find_upstream_for_path;

#[test]
fn exact_route_matches_with_query_string() {
    let config = test_config();
    let pool = find_upstream_for_path("/api?debug=1", &config).expect("route not found");
    assert_eq!(pool.id, "api");
}

#[test]
fn wildcard_route_matches_nested_path_with_query_string() {
    let config = test_config();
    let pool = find_upstream_for_path("/api/users?role=admin", &config).expect("route not found");
    assert_eq!(pool.id, "api");
}

#[test]
fn unknown_path_has_no_route() {
    let config = test_config();
    assert!(find_upstream_for_path("/admin?x=1", &config).is_none());
}
