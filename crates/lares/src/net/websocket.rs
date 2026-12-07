//! Lares upgrades and text transport for both Lares and Home Assistant.
use futures_util::{SinkExt as _, StreamExt as _};
use serde::Serialize;
#[cfg(feature = "server")]
use serde::de::DeserializeOwned;
use std::io;
#[cfg(feature = "server")]
use subtle::ConstantTimeEq as _;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader},
    net::TcpStream,
};
#[cfg(feature = "server")]
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Error, Message as WireMessage, Utf8Bytes,
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, WebSocketConfig},
    },
};
#[cfg(feature = "client")]
use {
    std::sync::{Arc, LazyLock},
    tokio_rustls::{
        TlsConnector,
        rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
    },
};

const MAX_HEADER: usize = 8192;
const MAX_MESSAGE: usize = 8 * 1024 * 1024;

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}
type Transport = Box<dyn Duplex>;
type WebSocket = WebSocketStream<BufReader<Transport>>;

pub(super) struct Socket(WebSocket);

pub(super) enum Message {
    Text(Utf8Bytes),
    Ping,
    Pong,
    Close,
}

impl Socket {
    async fn from_stream(stream: BufReader<Transport>, role: Role) -> Self {
        let limits = WebSocketConfig::default()
            .read_buffer_size(MAX_HEADER)
            .write_buffer_size(0)
            .max_frame_size(Some(MAX_MESSAGE))
            .max_message_size(Some(MAX_MESSAGE));
        Self(WebSocketStream::from_raw_socket(stream, role, Some(limits)).await)
    }

    #[cfg(feature = "server")]
    pub async fn connect(authority: &str, path: &str) -> io::Result<Self> {
        Self::connect_at(authority, path, None).await
    }

    pub async fn connect_at(authority: &str, path: &str, token: Option<&str>) -> io::Result<Self> {
        let stream = TcpStream::connect(authority).await?;
        stream.set_nodelay(true)?;
        Self::upgrade(Box::new(stream), authority, path, token).await
    }

    #[cfg(feature = "client")]
    pub async fn connect_tls(authority: &str, host: &str, path: &str, token: Option<&str>) -> io::Result<Self> {
        static TLS: LazyLock<TlsConnector> = LazyLock::new(|| {
            let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            TlsConnector::from(Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()))
        });
        let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let stream = TcpStream::connect(authority).await?;
        stream.set_nodelay(true)?;
        Self::upgrade(Box::new(TLS.connect(name, stream).await?), authority, path, token).await
    }

    async fn upgrade(stream: Transport, authority: &str, path: &str, token: Option<&str>) -> io::Result<Self> {
        let mut stream = BufReader::new(stream);
        if !path.starts_with('/') || !authority.bytes().chain(path.bytes()).all(|b| b.is_ascii_graphic()) {
            return Err(invalid("invalid WebSocket address"));
        }
        let key = generate_key();
        let authorization = token.map_or_else(String::new, |token| format!("Authorization: Bearer {token}\r\n"));
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n{authorization}\r\n"
        );
        stream.write_all(request.as_bytes()).await?;
        stream.flush().await?;
        let response = read_header(&mut stream).await?;
        let mut lines = response.lines();
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|status| status.parse::<u16>().ok())
            .ok_or_else(|| invalid("invalid WebSocket upgrade response status"))?;
        if status == 401 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Lares rejected the access token"));
        }
        if status != 101 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("WebSocket upgrade rejected (HTTP {status})"),
            ));
        }
        if !upgrade(&response)
            || header(&response, "Sec-WebSocket-Accept") != Some(derive_accept_key(key.as_bytes()).as_str())
            || header(&response, "Sec-WebSocket-Extensions").is_some()
            || header(&response, "Sec-WebSocket-Protocol").is_some()
        {
            return Err(invalid("WebSocket upgrade rejected"));
        }
        Ok(Self::from_stream(stream, Role::Client).await)
    }

    #[cfg(feature = "server")]
    pub async fn accept_at(stream: TcpStream, path: &str, token: Option<&str>) -> io::Result<Self> {
        stream.set_nodelay(true)?;
        let mut stream = BufReader::new(Box::new(stream) as Transport);
        let request = read_header(&mut stream).await?;
        let request_path = request.lines().next().and_then(|line| line.strip_prefix("GET ")?.strip_suffix(" HTTP/1.1"));
        if request_path != Some(path)
            || !upgrade(&request)
            || header(&request, "Sec-WebSocket-Version") != Some("13")
            || header(&request, "Origin").is_some()
        {
            return Err(invalid("invalid Lares WebSocket upgrade"));
        }
        if let Some(token) = token {
            let provided = header(&request, "Authorization").and_then(|value| value.strip_prefix("Bearer "));
            if !provided.is_some_and(|value| bool::from(value.as_bytes().ct_eq(token.as_bytes()))) {
                stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n").await?;
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
        }
        let key = header(&request, "Sec-WebSocket-Key").ok_or_else(|| invalid("missing WebSocket nonce"))?;
        let nonce = key.strip_suffix("==").ok_or_else(|| invalid("invalid WebSocket nonce"))?;
        if nonce.len() != 22 || !nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/') {
            return Err(invalid("invalid WebSocket nonce"));
        }
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            derive_accept_key(key.as_bytes())
        );
        stream.write_all(reply.as_bytes()).await?;
        Ok(Self::from_stream(stream, Role::Server).await)
    }

    #[cfg(feature = "server")]
    pub async fn receive<T: DeserializeOwned>(&mut self) -> io::Result<T> {
        loop {
            match self.message().await? {
                Message::Text(text) => return Ok(serde_json::from_str(&text)?),
                Message::Ping => self.flush().await?,
                Message::Pong => {}
                Message::Close => {
                    self.flush().await?;
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
            }
        }
    }

    pub async fn message(&mut self) -> io::Result<Message> {
        match self.0.next().await.transpose().map_err(socket_error)? {
            Some(WireMessage::Text(text)) => Ok(Message::Text(text)),
            Some(WireMessage::Ping(_)) => Ok(Message::Ping),
            Some(WireMessage::Pong(_)) => Ok(Message::Pong),
            Some(WireMessage::Close(_)) => Ok(Message::Close),
            Some(_) => Err(invalid("unsupported WebSocket frame")),
            None => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }

    pub async fn json(&mut self, value: &(impl Serialize + Sync)) -> io::Result<()> {
        self.text(serde_json::to_string(value)?).await
    }

    pub async fn text(&mut self, text: impl Into<Utf8Bytes>) -> io::Result<()> {
        self.send(WireMessage::Text(text.into())).await
    }

    #[cfg(feature = "server")]
    pub async fn ping(&mut self, body: &'static [u8]) -> io::Result<()> {
        self.send(WireMessage::Ping(body.into())).await
    }

    #[cfg(feature = "server")]
    pub async fn reject(&mut self) -> io::Result<()> {
        self.send(WireMessage::Close(Some(CloseFrame { code: CloseCode::Policy, reason: "".into() }))).await
    }

    // tungstenite queues the RFC 6455 reply to a ping or close when we read it.
    pub async fn flush(&mut self) -> io::Result<()> {
        match self.0.flush().await {
            Ok(()) | Err(Error::ConnectionClosed) => Ok(()),
            Err(error) => Err(socket_error(error)),
        }
    }

    async fn send(&mut self, frame: WireMessage) -> io::Result<()> {
        self.0.send(frame).await.map_err(socket_error)
    }
}

fn socket_error(error: Error) -> io::Error {
    if let Error::Io(error) = error { error } else { io::Error::new(io::ErrorKind::InvalidData, error) }
}

async fn read_header(stream: &mut (impl AsyncBufRead + Unpin)) -> io::Result<String> {
    let mut bytes = Vec::new();
    let mut stream = stream.take(MAX_HEADER as u64);
    while stream.read_until(b'\n', &mut bytes).await? > 0 {
        if bytes.ends_with(b"\r\n\r\n") {
            return String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
        }
    }
    Err(invalid(if stream.limit() == 0 { "WebSocket handshake too large" } else { "incomplete WebSocket handshake" }))
}

fn header<'headers>(request: &'headers str, name: &str) -> Option<&'headers str> {
    request
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

fn upgrade(request: &str) -> bool {
    let contains = |name, token: &str| {
        header(request, name).is_some_and(|value| value.split(',').any(|part| part.trim().eq_ignore_ascii_case(token)))
    };
    contains("Upgrade", "websocket") && contains("Connection", "upgrade")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;
    use tokio::io::duplex;

    #[tokio::test]
    async fn partial_frame() {
        let (mut peer, stream) = duplex(256);
        let stream = BufReader::new(Box::new(stream) as Transport);
        let mut reader = Socket::from_stream(stream, Role::Client).await;
        let payload = "a".repeat(126);
        peer.write_all(&[0x81, 126, 0]).await.unwrap();
        tokio::select! {
            biased;
            _ = reader.message() => panic!("incomplete header"),
            () = ready(()) => {}
        }
        peer.write_all(&[126]).await.unwrap();
        peer.write_all(payload.as_bytes()).await.unwrap();
        assert!(matches!(reader.message().await.unwrap(), Message::Text(text) if text == payload));
    }

    #[tokio::test]
    async fn buffered_text_and_control_frames_interoperate() {
        let (mut peer, stream) = duplex(256);
        let mut socket = Socket::from_stream(BufReader::new(Box::new(stream) as Transport), Role::Server).await;
        // An independent wire fixture: fragmented UTF-8 text with a ping between fragments.
        for (opcode, byte) in [(0x01, b'o'), (0x89, b'x'), (0x80, b'k')] {
            peer.write_all(&[opcode, 0x81, 1, 2, 3, 4, byte ^ 1]).await.unwrap();
        }
        assert!(matches!(socket.message().await.unwrap(), Message::Ping));
        socket.flush().await.unwrap();
        let mut pong = [0; 3];
        peer.read_exact(&mut pong).await.unwrap();
        assert_eq!(pong, [0x8a, 1, b'x']);
        assert!(matches!(socket.message().await.unwrap(), Message::Text(text) if text == "ok"));
        // Close code 1000 (0x03e8), masked with the first two key bytes.
        peer.write_all(&[0x88, 0x82, 1, 2, 3, 4, 0x02, 0xea]).await.unwrap();
        assert!(matches!(socket.message().await.unwrap(), Message::Close));
        socket.flush().await.unwrap();
        let mut close = [0; 4];
        peer.read_exact(&mut close).await.unwrap();
        assert_eq!(close, [0x88, 2, 0x03, 0xe8]);
    }

    #[test]
    fn websocket_handshake() {
        assert_eq!(derive_accept_key(b"dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }
}
