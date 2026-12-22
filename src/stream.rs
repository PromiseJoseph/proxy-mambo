use crate::proxy;
use crate::types::{Client, Config};
use std::io::Error;
use std::sync::Arc;
use tokio::net::TcpStream;

pub async fn handle_stream(
    client_stream: TcpStream,
    client: Client,
    config: Arc<Config>,
) -> Result<(), Error> {
    // One relay session per connection: `proxy::relay` reads the request
    // headers, connects an upstream, and relays bytes in both directions
    // until either side closes the connection. Re-routing subsequent requests
    // on the same connection (true keep-alive) is a future feature.
    let peer_addr = &client.peer_addr;

    match proxy::relay(client_stream, &client, config).await {
        Ok(()) => {
            tracing::info!(client = %peer_addr, "Finished proxying for client");
            Ok(())
        }
        Err(e) => {
            tracing::error!(client = %peer_addr, error = %e, "Proxying for client failed");
            Err(e)
        }
    }
}
