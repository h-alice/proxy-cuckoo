use std::env;
use std::net::SocketAddr;
use std::sync::Arc;

// logging
use tracing::{debug, error, info};
use tracing_subscriber::EnvFilter;

// concurrency runtime
use tokio::net::TcpListener;
use tokio::signal;

// http
use http_body_util::BodyExt;
use http_body_util::combinators::BoxBody;
use hyper::body::{Bytes, Incoming};
use hyper::header::{ACCEPT_ENCODING, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioIo;

/// Application state
///
/// This struct holds the shared state of the application.
#[derive(Clone)]
struct AppState {
    // The base url (including scheme) of the downstream server
    downstream_base: String,
    // The target accept-encoding header
    target_accept_encoding: HeaderValue,
    // The client for the downstream server
    client: Client<HttpConnector, BoxBody<Bytes, hyper::Error>>,
}

type AppError = Box<dyn std::error::Error + Send + Sync>;

/// Main handler for incoming requests
///
async fn handle_request(
    mut req: Request<Incoming>,
    state: Arc<AppState>,
    peer_addr: SocketAddr, // This is for proper logging
) -> Result<Response<BoxBody<Bytes, hyper::Error>>, AppError> {
    info!("[{}] Request: {} {}", peer_addr, req.method(), req.uri());

    // Modify the accept-encoding header
    // According to the documentation, if the map did have this
    // key present, the new value will replace the old value.
    //
    // Therefore, we don't need to remove the old value manually.
    req.headers_mut()
        .insert(ACCEPT_ENCODING, state.target_accept_encoding.clone());
    debug!(
        "[{}] Modified Accept-Encoding header to: {:?}",
        peer_addr, state.target_accept_encoding
    );

    // Construct the new URI
    let path_and_query = req
        .uri() // get the uri part
        .path_and_query() // get the path and query
        .map(|pq| pq.as_str()) // convert to string
        .unwrap_or(""); // if no path and query, return empty string

    // We expect downstream_base to not have a trailing slash for clean appending
    let base = state.downstream_base.trim_end_matches('/'); // remove the trailing slash from the base url, if any
    let new_uri_str = format!("{}{}", base, path_and_query); // append the path and query to the base url
    info!("[{}] Proxying to: {}", peer_addr, new_uri_str);

    // NOTE: I think the original documentation of `path_and_query` is a little bit poor, since it didn't
    // talk about the leading slash of the base url.
    // The truth is, the `path_and_query` will have a leading slash while casting to string.
    //
    // And that's why we need to remove the trailing slash from the base url to avoid the double slash.

    // Check if the new URI is valid
    let new_uri = match new_uri_str.parse::<Uri>() {
        Ok(uri) => uri, // Successfully parsed the new URI
        Err(_) => {
            error!("[{}] Invalid downstream URL: {}", peer_addr, new_uri_str);
            // Not a valid URI, return error response
            return Ok(Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(
                    // Friendly message passing to the client
                    http_body_util::Full::new(Bytes::from(
                        "Downstream URL is not a valid, \
                        if you are the system administrator, please check system log and settings for more details."
                    ))
                        .map_err(|never| match never {})
                        .boxed(),
                )
                .map_err(|e| {
                    AppError::from(format!(
                        "Proxy error: Failed to build response due to: {}",
                        e
                    ))
                })?);
        }
    };

    // Update the request's URI
    *req.uri_mut() = new_uri;

    // The proxy part
    // Convert the incoming body to a BoxBody to match the client's generic type
    let (parts, body) = req.into_parts();
    let boxed_body = body.boxed();
    let req = Request::from_parts(parts, boxed_body);

    // Forward the request
    let res = state.client.request(req).await.map_err(|e| {
        error!("[{}] Request failed: {:?}", peer_addr, e);
        e
    })?;
    info!("[{}] Response status: {}", peer_addr, res.status());

    // Convert the response body back to a BoxBody
    let (parts, res_body) = res.into_parts();
    let boxed_res_body = res_body.boxed();

    Ok(Response::from_parts(parts, boxed_res_body))
}

/// Signal handler
///
/// Handles the shutdown signal. Without the handler, the server won't be able
/// to process the stop signal from container runtime. (And cause container hanging!)
async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let downstream_base = env::var("DOWNSTREAM_BASE").expect("DOWNSTREAM_BASE must be set");
    let target_encoding_str =
        env::var("TARGET_ACCEPT_ENCODING").unwrap_or_else(|_| "blob".to_string());

    let target_accept_encoding =
        HeaderValue::from_str(&target_encoding_str).expect("Invalid TARGET_ACCEPT_ENCODING value");

    let client = Client::builder(hyper_util::rt::TokioExecutor::new()).build_http();

    let state = Arc::new(AppState {
        downstream_base,
        target_accept_encoding,
        client,
    });

    let port_str = env::var("LISTEN_PORT").unwrap_or_else(|_| "8000".to_string());
    let port = port_str
        .parse::<u16>()
        .expect("LISTEN_PORT must be a valid port number");

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = TcpListener::bind(addr).await?;

    info!("════════════════════════════════════════════════════════════════");
    info!("Proxy-Cuckoo");
    info!(""); // intentionally put an empty line here
    info!("Listening on:            http://{}", addr);
    info!("Downstream Base:         {}", state.downstream_base);
    info!("Target Accept-Encoding:  {}", target_encoding_str);
    info!("════════════════════════════════════════════════════════════════");

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res { // Incoming connection
                    Ok((stream, peer_addr)) => {
                        info!("════════════════════════════════════════════════════════════════");
                        info!("Incoming connection from: {}", peer_addr);

                        let io = TokioIo::new(stream);
                        let state = state.clone();

                        tokio::task::spawn(async move {
                            if let Err(err) = http1::Builder::new()
                                .serve_connection(io, service_fn(move |req| handle_request(req, state.clone(), peer_addr)))
                                .await
                            {
                                error!("Error serving connection from {}: {:?}", peer_addr, err);
                            }
                        });
                    }
                    Err(e) => error!("Accept error: {:?}", e),
                }
            }
            _ = shutdown_signal() => {
                info!("Shutdown signal received, starting graceful shutdown...");
                break;
            }
        }
    }

    Ok(())
}
