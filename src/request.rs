use crate::{
    algorithm,
    error::ProxyError,
    types::{Client, Config, Route, UpstreamPool},
};

/* Rewrite a raw client request so it can be forwarded to an upstream.

** Validates the header block, drops client-supplied `Host` and `X-Forwarded-*` headers
** rewrites `Host` to the chosen upstream address
** appends `X-Forwarded-Host` and `X-Forwarded-For`
** Returns the rewritten header bytes and the chosen upstream address.

*/
pub async fn update_request_headers(
    header: &[u8],
    client: &Client,
    config: &Config,
) -> Result<(Vec<u8>, String), ProxyError> {
    if !header.ends_with(b"\r\n\r\n") {
        return Err(ProxyError::BadRequest(Some(
            "Incomplete HTTP header".into(),
        )));
    }

    // Remove the final header separator temporarily.
    let header_content = &header[..header.len() - 4];

    let (method, path, version) = parse_request_line(header_content)?;
    tracing::info!(
        "Parsed request line: method={}, path={}, version={}",
        method,
        path,
        version
    );

    // Find the upstream pool for the requested path.
    let pool = find_upstream_for_path(path, config);

    if pool.is_none() {
        tracing::error!("No upstream found for path: {}", path);
        return Err(ProxyError::NotFound(Some(
            "Internal server error, contact administrator if error persists".into(),
        )));
    }

    tracing::info!("Found upstream pool  for path: {}, Pool: {:?}", path, pool);

    let upstream_pool = pool.unwrap();
    tracing::info!("Using upstream pool: {:?}", upstream_pool);
    let upstream = algorithm::use_algorithm(upstream_pool).await;

    let upstream_host = upstream
        .ok_or_else(|| {
            tracing::error!("No upstream available");
            ProxyError::InternalServerError(Some(
                "Internal server error, contact administrator if error persists".into(),
            ))
        })?
        .addr
        .clone();

    if upstream_host.contains('\r') || upstream_host.contains('\n') {
        tracing::error!("Invalid upstream Host value: {}", upstream_host);
        return Err(ProxyError::InternalServerError(Some(
            "Internal server error, contact administrator if error persists".into(),
        )));
    }

    let mut updated = Vec::with_capacity(header.len() + 128); //preallocate the vector with enough capacity to hold the original header and the new header items.
    let mut incoming_host: Option<Vec<u8>> = None;

    for (index, raw_line) in header_content.split(|byte| *byte == b'\n').enumerate() {
        // Remove the trailing CR so we can inspect the header line.
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);

        // Reject any line containing control characters other than tab.
        // prevents (header injection / request smuggling)..
        if contains_forbidden_bytes(line) {
            tracing::error!(client = %client.peer_addr, "Rejected request with control characters in a header line");
            return Err(ProxyError::BadRequest(Some(
                "Header line contains invalid characters".into(),
            )));
        }

        let colon = line.iter().position(|b| *b == b':');
        let name = colon.map(|pos| &line[..pos]).unwrap_or(&[]);

        let is_host = index > 0 && name.eq_ignore_ascii_case(b"Host");

        let is_forwarded_header = index > 0
            && (name.eq_ignore_ascii_case(b"x-forwarded-for")
                || name.eq_ignore_ascii_case(b"x-forwarded-host"));

        if is_host {
            if incoming_host.is_some() {
                return Err(ProxyError::BadRequest(Some(
                    "Multiple Host headers found".into(),
                )));
            }

            // Extract the value of the Host header.
            let value = &line[colon.unwrap() + 1..];
            let value = value.strip_prefix(b" ").unwrap_or(value);

            if value.is_empty() {
                return Err(ProxyError::BadRequest(Some(
                    "Host header has no value".into(),
                )));
            }

            incoming_host = Some(value.to_vec());

            updated.extend_from_slice(b"Host: ");
            updated.extend_from_slice(upstream_host.as_bytes());
            updated.extend_from_slice(b"\r\n");
        } else if is_forwarded_header {
            // Replace any client-supplied forwarding headers.
            continue;
        } else {
            updated.extend_from_slice(line);
            updated.extend_from_slice(b"\r\n");
        }
    }

    //Add Host if the request did not contain one.
    if incoming_host.is_none() {
        updated.extend_from_slice(b"Host: ");
        updated.extend_from_slice(upstream_host.as_bytes());
        updated.extend_from_slice(b"\r\n");
    }
    // Preserve the host the client originally requested.. to be changed to a validated or fixed host value.
    if let Some(host) = incoming_host {
        updated.extend_from_slice(b"X-Forwarded-Host: ");
        updated.extend_from_slice(&host);
        updated.extend_from_slice(b"\r\n");
    }

    // Record the remote client's IP.
    updated.extend_from_slice(b"X-Forwarded-For: ");
    updated.extend_from_slice(client.peer_addr.ip().to_string().as_bytes());
    updated.extend_from_slice(b"\r\n");

    // Restore the blank line separating headers from the body.
    updated.extend_from_slice(b"\r\n");

    Ok((updated, upstream_host))
}

// Returns true if the line contains a byte that must not appear inside a
// single HTTP header line.
pub fn contains_forbidden_bytes(line: &[u8]) -> bool {
    line.iter()
        .any(|b| *b < 0x09 || (*b > 0x0A && *b < 0x20) || *b == 0x7F)
}

// extract the method, path, and version from the request line.
fn parse_request_line(raw_header: &[u8]) -> Result<(&str, &str, &str), ProxyError> {
    let request_header = std::str::from_utf8(raw_header)
        .map_err(|_| ProxyError::BadRequest(Some("HTTP header is not valid UTF-8".into())))?;

    let request_line = request_header
        .lines()
        .next()
        .ok_or_else(|| ProxyError::BadRequest(Some("Missing HTTP request line".into())))?;

    // tracing::info!("Request line: {}", request_line);

    let mut parts = request_line.split_whitespace();

    let method = parts
        .next()
        .ok_or_else(|| ProxyError::BadRequest(Some("Missing HTTP method".into())))?;
    let path = parts
        .next()
        .ok_or_else(|| ProxyError::BadRequest(Some("Missing request path".into())))?;
    let version = parts
        .next()
        .ok_or_else(|| ProxyError::BadRequest(Some("Missing HTTP version".into())))?;
    Ok((method, path, version))
}

/// Find the upstream pool that serves the given request target.
pub fn find_upstream_for_path<'a>(path: &str, config: &'a Config) -> Option<&'a UpstreamPool> {
    let routes: &[Route] = config.get_routes();

    // The request target may carry a query string, e.g. `/api/users?role=admin`.
    let path_only = path.split_once('?').map_or(path, |(path, _query)| path);

    let route = routes.iter().find(|route| {
        if let Some(prefix) = route.path.strip_suffix("/*") {
            path_only == prefix
                || path_only.starts_with(&format!("{}/", prefix.trim_end_matches('/')))
        } else {
            route.path == path_only
        }
    });

    if let Some(route) = route {
        config.get_upstream_pool(&route.pool_id) // Use the pool_id to find the upstream
    } else {
        None
    }
}
