use crate::config::settings::AppSettings;
use crate::stream::handle_stream;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tracing_subscriber;
mod algorithm;
mod config;
mod error;
mod proxy;
mod request;
mod response;
mod stream;
mod types;
use crate::types::Client;

#[tokio::main]
async fn main() {
    let settings = AppSettings::load("Config.toml").expect("Failed to load configuration");

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(&settings.logging.level));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .init();

    let config = Arc::new(
        settings
            .into_runtime_config()
            .expect("invalid  proxy configuration"),
    );

    let listener: TcpListener = match TcpListener::bind(config.get_proxy_addr()).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(error = %error, address = %config.get_proxy_addr(), "Failed to bind proxy listener");
            std::process::exit(1);
        }
    };

    tracing::info!(
        address = %listener.local_addr().unwrap(),
        "ProxyMambo is listening"
    );

    let mut connections = JoinSet::new();

    let shutdown_signal = tokio::signal::ctrl_c();
    tokio::pin!(shutdown_signal);

    loop {
        tokio::select! {

            // === Listen for new connections === //
            result = listener.accept() => {
                let (stream, peer_addr) = match result {
                    Ok(connection) => connection,
                    Err(error) => {
                        tracing::error!(error = %error, "Failed to accept connection");
                        continue;
                    }
                };

                tracing::info!(client = %peer_addr, "Accepted client connection");

                let client = Client { peer_addr };
                let config = Arc::clone(&config);

                connections.spawn(async move {
                    if let Err(error) = handle_stream(stream, client, config).await {
                        tracing::error!(
                            client = %peer_addr,
                            error = %error,
                            "Error handling client connection"
                        );
                    }
                });
            }

            //  === Reap completed connection tasks === //
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(error) = result {
                    tracing::error!(error = %error, "Connection task failed");
                }
            }

            // === Listen for Ctrl+C === //
            result = &mut shutdown_signal => {
                match result {
                    Ok(()) => {
                        tracing::info!("Shutdown signal received");
                    }
                    Err(error) => {
                        tracing::error!(error = %error, "Failed to listen for shutdown signal");
                    }
                }

                break;
            }
        }
    }

    // Stop accepting new connections and wait for active connections
    tracing::info!(
        active_connections = connections.len(),
        "Waiting for active connections to finish"
    );

    while let Some(result) = connections.join_next().await {
        if let Err(error) = result {
            tracing::error!(error = %error, "Connection task failed during shutdown");
        }
    }

    tracing::info!("ProxyMambo shut down gracefully");
}
