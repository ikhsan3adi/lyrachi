//! Local WebSocket server for the WebNowPlaying browser extension.

mod hub;
mod position;
mod protocol;

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use self::hub::{Hub, Input};
use super::backend::{BoxFuture, MediaBackend};
use super::composite::{ExponentialBackoff, jitter_seed};
use super::config::{STORE_ORIGIN, is_valid_extension_origin};
use super::{
    BackendKind, ControlError, MediaError, MediaEvent, MediaSnapshot, PlayerCommand,
    PlayerSnapshot, WebNowPlayingConfig,
};

const MAX_TEXT_BYTES: usize = 64 * 1024;

/// Covers arrive as PNG frames. Refusing a large one would close the
/// connection, and the extension would reconnect and send it again.
const MAX_COVER_BYTES: usize = 64 * 1024 * 1024;

const INPUT_CAPACITY: usize = 64;
const OUTGOING_CAPACITY: usize = 8;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LOGGED_REJECTIONS: usize = 8;

#[derive(Debug, Clone)]
pub struct WebNowPlayingBackend {
    config: WebNowPlayingConfig,
    hub: Arc<Mutex<Option<mpsc::Sender<Input>>>>,
}

impl WebNowPlayingBackend {
    pub fn new(config: WebNowPlayingConfig) -> Self {
        Self {
            config,
            hub: Arc::default(),
        }
    }

    fn hub(&self) -> MutexGuard<'_, Option<mpsc::Sender<Input>>> {
        self.hub
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl MediaBackend for WebNowPlayingBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::WebNowPlaying
    }

    fn probe<'a>(
        &'a self,
        _player_filter: Option<&'a str>,
    ) -> BoxFuture<'a, Result<MediaSnapshot, MediaError>> {
        Box::pin(async {
            Ok(MediaSnapshot {
                backend: BackendKind::WebNowPlaying,
                ..MediaSnapshot::default()
            })
        })
    }

    fn start_monitor<'a>(
        &'a self,
        player_filter: Option<String>,
        tx: mpsc::Sender<MediaEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<JoinHandle<()>, MediaError>> {
        let config = self.config.clone();
        Box::pin(async move {
            let (inputs, hub_rx) = mpsc::channel(INPUT_CAPACITY);
            *self.hub() = Some(inputs.clone());
            Ok(tokio::spawn(async move {
                tokio::join!(
                    hub::run(Hub::new(player_filter), hub_rx, tx, cancel.clone()),
                    run_server_loop(config, inputs, cancel),
                );
            }))
        })
    }

    fn control<'a>(
        &'a self,
        player: &'a PlayerSnapshot,
        command: &'a PlayerCommand,
    ) -> BoxFuture<'a, Result<(), ControlError>> {
        let hub = self.hub().clone();
        Box::pin(async move {
            let failed = |reason: &str| ControlError::Failed(reason.to_string());
            let (reply, result) = oneshot::channel();
            let input = Input::Command {
                player: player.clone(),
                command: command.clone(),
                reply,
            };
            hub.ok_or_else(|| failed("webnowplaying is not running"))?
                .send(input)
                .await
                .map_err(|_| failed("webnowplaying stopped"))?;
            tokio::time::timeout(COMMAND_TIMEOUT, result)
                .await
                .map_err(|_| failed("the extension did not answer"))?
                .map_err(|_| failed("the browser disconnected"))?
        })
    }
}

async fn run_server_loop(
    config: WebNowPlayingConfig,
    inputs: mpsc::Sender<Input>,
    cancel: CancellationToken,
) {
    let mut backoff = ExponentialBackoff::default();
    loop {
        if cancel.is_cancelled() {
            return;
        }

        match TcpListener::bind((config.bind_address, config.port)).await {
            Ok(listener) => {
                backoff.reset();
                let result =
                    serve_listener(listener, config.clone(), inputs.clone(), cancel.clone()).await;
                if let Err(error) = result {
                    warn!(%error, "webnowplaying listener stopped");
                }
            }
            Err(error) => {
                debug!(%error, "webnowplaying bind failed");
            }
        }

        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(backoff.next_delay_with_jitter(jitter_seed())) => {}
        }
    }
}

async fn serve_listener(
    listener: TcpListener,
    config: WebNowPlayingConfig,
    inputs: mpsc::Sender<Input>,
    cancel: CancellationToken,
) -> Result<(), std::io::Error> {
    let rejections = Rejections::default();
    loop {
        let (stream, _) = tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            result = listener.accept() => result?,
        };
        let config = config.clone();
        let rejections = rejections.clone();
        let inputs = inputs.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            handle_connection(stream, config, rejections, inputs, cancel).await;
        });
    }
}

async fn handle_connection(
    stream: TcpStream,
    config: WebNowPlayingConfig,
    rejections: Rejections,
    inputs: mpsc::Sender<Input>,
    cancel: CancellationToken,
) {
    let auth = HandshakeAuth {
        allowed_origins: config.allowed_origins.clone(),
        token: config.token.clone(),
        rejections,
    };

    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_COVER_BYTES))
        .max_frame_size(Some(MAX_COVER_BYTES));
    let mut socket = match accept_hdr_async_with_config(stream, auth, Some(limits)).await {
        Ok(socket) => socket,
        Err(error) => {
            debug!(%error, "webnowplaying handshake rejected");
            return;
        }
    };
    if let Err(error) = socket.send(Message::text(protocol::GREETING)).await {
        debug!(%error, "webnowplaying greeting failed");
        return;
    }

    static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(0);
    let connection = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
    let (outgoing, mut commands) = mpsc::channel(OUTGOING_CAPACITY);
    let connected = Input::Connected {
        connection,
        outgoing,
    };
    if inputs.send(connected).await.is_err() {
        return;
    }
    loop {
        let message = tokio::select! {
            _ = cancel.cancelled() => break,
            Some(command) = commands.recv() => {
                if let Err(error) = socket.send(Message::text(command)).await {
                    debug!(%error, "webnowplaying command failed");
                    break;
                }
                continue;
            }
            message = socket.next() => message,
        };
        let text = match message {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(_))) | None => break,
            Some(Ok(_)) => continue,
            Some(Err(error)) => {
                debug!(%error, "webnowplaying socket error");
                break;
            }
        };
        if text.len() > MAX_TEXT_BYTES {
            debug!("webnowplaying message exceeded size limit");
            continue;
        }
        if let Some(message) = protocol::parse(&text) {
            let input = Input::Message {
                connection,
                message,
            };
            if inputs.send(input).await.is_err() {
                break;
            }
        }
    }
    let _ = inputs.send(Input::Disconnected { connection }).await;
}

struct HandshakeAuth {
    allowed_origins: Vec<String>,
    token: Option<String>,
    rejections: Rejections,
}

/// Rejected extensions keep retrying, so each one is logged only once.
#[derive(Debug, Clone, Default)]
struct Rejections(Arc<Mutex<HashSet<String>>>);

impl Rejections {
    fn report(&self, origin: &str) -> bool {
        if !is_valid_extension_origin(origin) {
            return false;
        }
        let mut seen = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if seen.len() >= MAX_LOGGED_REJECTIONS || !seen.insert(origin.to_string()) {
            return false;
        }
        warn!(
            "webnowplaying: rejected an unknown extension. If it is WebNowPlaying, add this under [media.webnowplaying]: allowed_origins = [\"{origin}\"]"
        );
        true
    }
}

impl Callback for HandshakeAuth {
    #[allow(clippy::result_large_err)]
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        let origin = request
            .headers()
            .get("origin")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if !origin_allowed(origin, &self.allowed_origins) {
            self.rejections.report(origin);
            return Err(reject(StatusCode::FORBIDDEN));
        }
        if !token_allowed(request, self.token.as_deref()) {
            return Err(reject(StatusCode::UNAUTHORIZED));
        }
        Ok(response)
    }
}

fn reject(status: StatusCode) -> ErrorResponse {
    Response::builder()
        .status(status)
        .body(Some(status.as_str().to_string()))
        .expect("static websocket error response")
}

fn token_allowed(request: &Request, token: Option<&str>) -> bool {
    let Some(token) = token else {
        return true;
    };
    if request
        .headers()
        .get("x-lyrachi-token")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == token)
    {
        return true;
    }
    request.uri().query().is_some_and(|query| {
        query
            .split('&')
            .any(|pair| pair == format!("token={token}"))
    })
}

pub fn origin_allowed(origin: &str, allowed: &[String]) -> bool {
    origin == STORE_ORIGIN
        || (is_valid_extension_origin(origin)
            && allowed.iter().any(|candidate| candidate == origin))
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

    use super::*;
    use crate::media::PlayerKind;

    fn config(port: u16) -> WebNowPlayingConfig {
        WebNowPlayingConfig {
            enabled: true,
            bind_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
            allowed_origins: vec!["chrome-extension://abcdefghijklmnop".to_string()],
            token: None,
        }
    }

    fn request(url: &str, origin: &str) -> Request {
        let mut request = url.into_client_request().unwrap();
        request
            .headers_mut()
            .insert("origin", HeaderValue::from_str(origin).unwrap());
        request
    }

    fn free_port() -> u16 {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    }

    async fn connect(port: u16) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
        for _ in 0..40 {
            let request = request(
                &format!("ws://127.0.0.1:{port}"),
                "chrome-extension://abcdefghijklmnop",
            );
            match connect_async(request).await {
                Ok((socket, _)) => return socket,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
        panic!("the server never came up");
    }

    #[test]
    fn origin_validation_accepts_only_exact_extension_origins() {
        let allowed = vec!["chrome-extension://abcdefghijklmnop".to_string()];
        assert!(origin_allowed(
            "chrome-extension://abcdefghijklmnop",
            &allowed
        ));
        assert!(!origin_allowed("chrome-extension://other", &allowed));
        assert!(!origin_allowed(
            "chrome-extension://*",
            &["chrome-extension://*".to_string()]
        ));
        assert!(origin_allowed(STORE_ORIGIN, &[]));
        assert!(!origin_allowed("moz-extension://1234-abcd", &[]));
        assert!(!origin_allowed("http://localhost", &allowed));
        assert!(!origin_allowed("https://example.com", &allowed));
    }

    const ADDED: &str = "0 12 12|YouTube Music|Yellow|Coldplay|Parachutes|https://example.com/a.jpg|0|42|267|100|0|1|0|0|1|1|1|1|1|1|0|0|0|1000|1000|1000|";

    async fn next_event(rx: &mut mpsc::Receiver<MediaEvent>) -> MediaEvent {
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("event in time")
            .expect("open channel")
    }

    #[test]
    fn a_rejected_extension_is_logged_once() {
        let rejections = Rejections::default();
        assert!(rejections.report("moz-extension://1234-abcd"));
        assert!(!rejections.report("moz-extension://1234-abcd"));
        assert!(!rejections.report("https://example.com"));
    }

    #[tokio::test]
    async fn greets_the_extension_and_follows_its_player() {
        let port = free_port();
        let (tx, mut rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        let backend = WebNowPlayingBackend::new(config(port));
        let handle = backend
            .start_monitor(None, tx, cancel.clone())
            .await
            .unwrap();

        let mut socket = connect(port).await;
        assert_eq!(
            socket.next().await.unwrap().unwrap(),
            Message::text(protocol::GREETING)
        );
        for message in [
            Message::text("4 1"),
            Message::binary(vec![0; 100_000]),
            Message::text(ADDED),
        ] {
            socket.send(message).await.unwrap();
        }

        assert!(matches!(
            next_event(&mut rx).await,
            MediaEvent::PlayerChanged { id, backend: BackendKind::WebNowPlaying, .. }
                if id == "YouTube Music"
        ));
        assert!(matches!(
            next_event(&mut rx).await,
            MediaEvent::TrackChanged(track) if track.title == "Yellow"
        ));

        let player = PlayerSnapshot {
            id: "YouTube Music".to_string(),
            kind: PlayerKind::Browser,
            backend: BackendKind::WebNowPlaying,
        };
        let press = backend.control(&player, &PlayerCommand::Next);
        let answer = async {
            let command = socket.next().await.unwrap().unwrap();
            assert_eq!(command, Message::text("12 1 2"));
            socket.send(Message::text("3 1 1")).await.unwrap();
        };
        let (pressed, ()) = tokio::join!(press, answer);
        assert_eq!(pressed, Ok(()));
        assert!(matches!(
            backend.control(&player, &PlayerCommand::Next).await,
            Err(ControlError::Failed(_))
        ));

        socket.close(None).await.unwrap();
        while next_event(&mut rx).await != MediaEvent::NoPlayer {}

        cancel.cancel();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_rejects_http_and_unlisted_origins() {
        for origin in ["http://localhost", "chrome-extension://notallowed"] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let (inputs, _rx) = mpsc::channel(8);
            let cancel = CancellationToken::new();
            let server = tokio::spawn(serve_listener(
                listener,
                config(address.port()),
                inputs,
                cancel.clone(),
            ));

            let result = connect_async(request(&format!("ws://{address}"), origin)).await;
            assert!(result.is_err(), "{origin} must be rejected");

            cancel.cancel();
            let _ = server.await;
        }
    }

    #[tokio::test]
    async fn websocket_server_rebinds_after_transient_failure() {
        let blocker = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = blocker.local_addr().unwrap().port();
        let (tx, mut rx) = mpsc::channel(16);
        let cancel = CancellationToken::new();
        let backend = WebNowPlayingBackend::new(config(port));
        let handle = backend
            .start_monitor(None, tx, cancel.clone())
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(700)).await;
        drop(blocker);

        let mut socket = connect(port).await;
        socket.send(Message::text(ADDED)).await.unwrap();
        let event = next_event(&mut rx).await;
        assert!(matches!(event, MediaEvent::PlayerChanged { .. }));

        cancel.cancel();
        let _ = handle.await;
    }
}
