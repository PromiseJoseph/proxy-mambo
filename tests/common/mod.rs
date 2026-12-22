//! Shared fixtures for the integration tests.
//!
//! Every file directly under `tests/` compiles as its own crate, so this
//! module is pulled in with `mod common;` from each test file. Each test
//! crate gets its own private copy of the fixtures, and not every test file
//! uses every fixture — hence the allow below.

#![allow(dead_code)]

use proxy_mambo::types::{Client, Config, LoadBalancingAlgorithm, Route, Upstream, UpstreamPool};
use std::net::SocketAddr;
use std::sync::{Arc, atomic::AtomicUsize};

/// A config mirroring `Config.toml`: `/api` and `/api/*` go to the `api`
/// pool, `/` goes to the `guest` pool.
pub fn test_config() -> Config {
    let mut config = Config::default();

    config.new_upstream_pools(vec![
        UpstreamPool {
            id: "api".to_string(),
            algorithm: LoadBalancingAlgorithm::RoundRobin {
                current_index: Arc::new(AtomicUsize::new(0)),
            },
            upstreams: vec![Upstream {
                id: "api-1".to_string(),
                addr: "127.0.0.1:8000".to_string(),
            }],
        },
        UpstreamPool {
            id: "guest".to_string(),
            algorithm: LoadBalancingAlgorithm::RoundRobin {
                current_index: Arc::new(AtomicUsize::new(0)),
            },
            upstreams: vec![
                Upstream {
                    id: "guest-1".to_string(),
                    addr: "127.0.0.1:8001".to_string(),
                },
                Upstream {
                    id: "guest-2".to_string(),
                    addr: "127.0.0.1:8002".to_string(),
                },
            ],
        },
    ]);

    config.set_routes(vec![
        Route {
            path: "/api".to_string(),
            pool_id: "api".to_string(),
        },
        Route {
            path: "/api/*".to_string(),
            pool_id: "api".to_string(),
        },
        Route {
            path: "/".to_string(),
            pool_id: "guest".to_string(),
        },
    ]);

    config
}

/// A fake client connection coming from a well-known address.
pub fn test_client() -> Client {
    Client {
        peer_addr: "127.0.0.1:5555".parse::<SocketAddr>().unwrap(),
    }
}
