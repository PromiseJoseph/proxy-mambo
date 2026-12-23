use crate::error::ProxyError;
use crate::request;
use crate::response::send_error_response;
use crate::types::{Client, Config, ErrorResponse};
use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

pub async fn relay(
    mut client_stream: TcpStream,
    client: &Client,
    config: Arc<Config>,
) -> Result<(), Error> {
    // Connect to the upstream server

    let mut request_buffer = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];

    let max_header_size = config.get_max_header_size();

    // Read the request headers from the client stream until we find the end of the headers or exceed the maximum header size.
    let header_end_pos = loop {
        let bytes_read = match client_stream.read(&mut chunk).await {
            Ok(bytes) => bytes,
            Err(e) => {
                send_request_error(&mut client_stream, &ProxyError::BadRequest(None), None).await?;
                return Err(Error::other(format!(
                    "Failed to read from client stream: {}",
                    e
                )));
            }
        };

        if bytes_read == 0 {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "Client closed before sending complete HTTP headers",
            ));
        }

        request_buffer.extend_from_slice(&chunk[..bytes_read]);

        if let Some(end) = find_header_end(&request_buffer) {
            if end > max_header_size {
                send_request_error(
                    &mut client_stream,
                    &ProxyError::RequestHeaderFieldsTooLarge(None),
                    None,
                )
                .await?;

                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "HTTP headers are too large",
                ));
            }
            break end;
        } //to be addressed as a http response with status code 431 Request Header Fields Too Large..

        if request_buffer.len() > max_header_size {
            tracing::error!(
                "HTTP headers exceeded maximum size: {} bytes",
                request_buffer.len()
            );
            send_request_error(
                &mut client_stream,
                &ProxyError::RequestHeaderFieldsTooLarge(None),
                None,
            )
            .await?;
            return Err(Error::new(
                ErrorKind::InvalidData,
                "HTTP headers are too large",
            ));
        }
    };

    // Modify only the HTTP headers.
    let (updated_headers, upstream_addr) =
        match request::update_request_headers(&request_buffer[..header_end_pos], client, &config)
            .await
        {
            Ok((headers, addr)) => (headers, addr),

            Err(e) => {
                tracing::error!(error = ?&e, "Failed to update request headers");

                let message = match &e {
                    ProxyError::BadRequest(msg)
                    | ProxyError::NotFound(msg)
                    | ProxyError::RequestHeaderFieldsTooLarge(msg)
                    | ProxyError::UpstreamUnavailable(msg)
                    | ProxyError::BadGateway(msg)
                    | ProxyError::InternalServerError(msg)
                    | ProxyError::ConnectTimeout(msg)
                    | ProxyError::Forbidden(msg) => msg.as_deref(),
                };

                send_request_error(&mut client_stream, &e, message).await?;
                return Ok(());
            }
        };

    let mut upstream_stream = match connect_to_upstream(
        &upstream_addr,
        Duration::from_secs(config.connection_timeout),
    )
    .await
    {
        Ok(strm) => strm,
        Err(e) => {
            tracing::error!(error = ?e, "Failed to connect to upstream");
            send_error_response(&mut client_stream, ErrorResponse::from(&e), None).await?;

            return Ok(());
        }
    };

    // Send the updated headers.
    let mut forwarded = updated_headers;
    forwarded.extend_from_slice(&request_buffer[header_end_pos..]);

    upstream_stream.write_all(&forwarded).await?;

    // Relay bytes in both directions.
    // Run one pump per direction,each with an *idle* deadlines
    // to prevent a connection that goes quiet right after the connect
    // from being relayed forever.
    // The timer resets on every chunk,
    // a slow-but-flowing response survives, while a silent one is cut off.

    let idle = Duration::from_secs(config.read_timeout);

    let (mut client_reader, mut client_writer) = client_stream.into_split();
    let (mut upstream_reader, mut upstream_writer) = upstream_stream.into_split();

    let (
        (client_to_upstream, client_to_upstream_res),
        (upstream_to_client, upstream_to_client_res),
    ) = tokio::join!(
        pump(&mut client_reader, &mut upstream_writer, idle),
        pump(&mut upstream_reader, &mut client_writer, idle),
    );

    // If the upstream never sent a single byte and its pump died to the
    // idle timeout, the client sees afresh 504..

    if upstream_to_client == 0
        && matches!(&upstream_to_client_res, Err(e) if e.kind() == ErrorKind::TimedOut)
    {
        tracing::warn!(
            upstream = %upstream_addr,
            "Upstream stayed silent for {:?}; sending 504",
            idle
        );
        send_error_response(&mut client_writer, ErrorResponse::GatewayTimeout, None).await?;
    } else if client_to_upstream_res.is_err() || upstream_to_client_res.is_err() {
        tracing::warn!(
            client_to_upstream = ?client_to_upstream_res,
            upstream_to_client = ?upstream_to_client_res,
            "relay ended in error"
        );
    }

    tracing::info!(
        client = %client.peer_addr,
        upstream = %upstream_addr,
        "Relayed {} bytes from client to upstream and {} bytes from upstream to client",
        client_to_upstream,
        upstream_to_client
    );

    Ok(())
}

/*
====
Copy bytes from `src` to `dst` until `src` reaches EOF or errors, 0r until no data arrives for a full `idle` window.

Returns the number of bytes copied even on error
===
*/
async fn pump<R, W>(src: &mut R, dst: &mut W, idle: Duration) -> (u64, std::io::Result<()>)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = [0u8; 4096];
    let mut total = 0u64;

    loop {
        match tokio::time::timeout(idle, src.read(&mut buf)).await {
            // `idle` elapsed with no data in this direction.
            Err(_) => return (total, Err(Error::new(ErrorKind::TimedOut, "idle timeout"))),
            // EOF: half-close the destination's write side, then stop.
            Ok(Ok(0)) => {
                let _ = dst.shutdown().await;
                return (total, Ok(()));
            }
            Ok(Ok(n)) => {
                total += n as u64;
                if dst.write_all(&buf[..n]).await.is_err() {
                    return (total, Err(Error::other("write to destination failed")));
                }
            }
            // The source read failed (reset, broken pipe, ...).
            Ok(Err(e)) => return (total, Err(e)),
        }
    }
}

//=== handles connection to upstream ===//
pub async fn connect_to_upstream(
    upstream_addr: &str,
    timeout: Duration,
) -> Result<TcpStream, ProxyError> {
    tracing::info!("Connecting to an upstream server at {}", upstream_addr);

    // Wrap the connect future in a timer. If the OS has not given us an
    // answer-- success OR refusal -- within `timeout`, the timer wins and
    // the pending connect is dropped.
    match tokio::time::timeout(timeout, TcpStream::connect(upstream_addr)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(ProxyError::BadGateway(Some(format!(
            "Failed to connect to upstream {upstream_addr}: {e}"
        )))),
        Err(_elapsed) => Err(ProxyError::ConnectTimeout(Some(format!(
            "Upstream {upstream_addr} did not accept the connection within {timeout:?}"
        )))),
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

async fn send_request_error(
    client_stream: &mut TcpStream,
    error: &ProxyError,
    message: Option<&str>,
) -> std::io::Result<()> {
    let response = ErrorResponse::from(error);
    send_error_response(client_stream, response, message).await
}
