//! Web socket messages: JSON text for Home Assistant and the radars, postcard frames between Lares ends.
use futures_util::{SinkExt as _, StreamExt as _};
use serde::Serialize;
use std::{env, fs, io, mem};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{
        Bytes, Error, Message,
        client::IntoClientRequest as _,
        http::{StatusCode, header::AUTHORIZATION},
        protocol::WebSocketConfig,
    },
};
#[cfg(feature = "server")]
use {
    serde::de::DeserializeOwned,
    subtle::ConstantTimeEq as _,
    tokio_tungstenite::{
        accept_hdr_async_with_config,
        tungstenite::{
            handshake::server::{ErrorResponse, Request, Response},
            http::header::ORIGIN,
            protocol::{CloseFrame, frame::coding::CloseCode},
        },
    },
};

#[cfg(any(not(target_os = "android"), feature = "server"))]
pub const LOCAL_ADDRESS: &str = "127.0.0.1:8765";

pub fn secret(name: &str) -> io::Result<Option<String>> {
    if let Some(path) = env::var_os(format!("{name}_FILE")) {
        let value = fs::read_to_string(path)?.trim().to_owned();
        if value.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name}_FILE is empty")));
        }
        return Ok(Some(value));
    }
    Ok(env::var(name).ok().filter(|value| !value.is_empty()))
}

pub fn access_token() -> io::Result<Option<String>> {
    let token = secret("LARES_ACCESS_TOKEN")?;
    if token.as_ref().is_some_and(|value| value.len() > 1024 || !value.bytes().all(|b| b.is_ascii_graphic())) {
        return Err(invalid("invalid Lares access token"));
    }
    Ok(token)
}

pub fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub struct Socket {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
    awaiting_pong: bool,
}

fn limits() -> WebSocketConfig {
    const MAX_MESSAGE: Option<usize> = Some(8 * 1024 * 1024);
    let buffers = WebSocketConfig::default().read_buffer_size(8192).write_buffer_size(0);
    buffers.max_frame_size(MAX_MESSAGE).max_message_size(MAX_MESSAGE)
}

impl Socket {
    pub async fn connect(url: &str, token: Option<&str>) -> io::Result<Self> {
        let mut request = url.into_client_request().map_err(socket_error)?;
        if let Some(token) = token {
            let bearer = format!("Bearer {token}").parse().map_err(io::Error::other)?;
            request.headers_mut().insert(AUTHORIZATION, bearer);
        }
        let (stream, _) = connect_async_with_config(request, Some(limits()), true).await.map_err(socket_error)?;
        Ok(Self { stream, awaiting_pong: false })
    }

    /// Accepts a connection at `path`, with the bearer token if one is required.
    #[cfg(feature = "server")]
    pub async fn accept(stream: TcpStream, path: &str, token: Option<&str>) -> io::Result<Self> {
        stream.set_nodelay(true)?;
        let check = |request: &Request, response: Response| {
            let authorization = request.headers().get(AUTHORIZATION).map_or(&b""[..], |value| value.as_bytes());
            let provided = authorization.strip_prefix(b"Bearer ");
            let status = if request.uri() != path || request.headers().contains_key(ORIGIN) {
                StatusCode::FORBIDDEN
            } else if token.is_some_and(|token| !provided.is_some_and(|given| given.ct_eq(token.as_bytes()).into())) {
                StatusCode::UNAUTHORIZED
            } else {
                return Ok(response);
            };
            let mut refusal = ErrorResponse::new(None);
            *refusal.status_mut() = status;
            Err(refusal)
        };
        let stream = accept_hdr_async_with_config(MaybeTlsStream::Plain(stream), check, Some(limits()));
        Ok(Self { stream: stream.await.map_err(socket_error)?, awaiting_pong: false })
    }

    /// The next text or binary message, or `None` once the peer closes. Reading also answers its pings and close.
    pub async fn next(&mut self) -> io::Result<Option<Bytes>> {
        loop {
            match self.stream.next().await.transpose() {
                Ok(Some(Message::Text(text))) => return Ok(Some(text.into())),
                Ok(Some(Message::Binary(bytes))) => return Ok(Some(bytes)),
                Ok(Some(Message::Pong(_))) => self.awaiting_pong = false,
                Ok(Some(Message::Ping(_))) => {}
                Ok(Some(Message::Close(_))) => {
                    return match self.stream.flush().await {
                        Ok(()) | Err(Error::ConnectionClosed) => Ok(None),
                        Err(error) => Err(socket_error(error)),
                    };
                }
                Ok(Some(_)) => return Err(invalid("unsupported WebSocket frame")),
                Ok(None) | Err(Error::ConnectionClosed) => return Ok(None),
                Err(error) => return Err(socket_error(error)),
            }
        }
    }

    #[cfg(feature = "server")]
    pub async fn receive<T: DeserializeOwned>(&mut self) -> io::Result<T> {
        let text = self.next().await?.ok_or(io::ErrorKind::ConnectionAborted)?;
        Ok(serde_json::from_slice(&text)?)
    }

    #[cfg(feature = "server")]
    pub async fn json(&mut self, value: &(impl Serialize + Sync)) -> io::Result<()> {
        self.send(Message::text(serde_json::to_string(value)?)).await
    }

    /// Sends a value to the other Lares end as one postcard frame.
    #[cfg(any(feature = "client", test))]
    pub async fn frame(&mut self, value: &(impl Serialize + Sync)) -> io::Result<()> {
        self.binary(super::encode(value)?).await
    }

    pub async fn binary(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        self.send(Message::binary(bytes)).await
    }

    /// Pings the peer, or fails if it never answered the last ping.
    pub async fn heartbeat(&mut self) -> io::Result<()> {
        if mem::replace(&mut self.awaiting_pong, true) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.send(Message::Ping("lares".into())).await
    }

    #[cfg(feature = "server")]
    pub async fn reject(&mut self) -> io::Result<()> {
        self.send(Message::Close(Some(CloseFrame { code: CloseCode::Policy, reason: "".into() }))).await
    }

    async fn send(&mut self, message: Message) -> io::Result<()> {
        self.stream.send(message).await.map_err(socket_error)
    }
}

fn socket_error(error: Error) -> io::Error {
    match error {
        Error::Io(error) => error,
        Error::Http(response) if response.status() == StatusCode::UNAUTHORIZED => {
            io::Error::new(io::ErrorKind::PermissionDenied, "Lares rejected the access token")
        }
        error => io::Error::new(io::ErrorKind::InvalidData, error),
    }
}

#[cfg(test)]
#[cfg(feature = "server")]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpListener,
        time::timeout,
    };
    use tokio_tungstenite::tungstenite::protocol::Role;

    async fn pair() -> (TcpStream, Socket) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let stream = MaybeTlsStream::Plain(listener.accept().await.unwrap().0);
        let stream = WebSocketStream::from_raw_socket(stream, Role::Server, Some(limits())).await;
        (peer, Socket { stream, awaiting_pong: false })
    }

    #[tokio::test]
    async fn a_cancelled_read_keeps_its_partial_frame() {
        let (mut peer, mut socket) = pair().await;
        // A masked text frame with a 16-bit length, cut off halfway through the length.
        peer.write_all(&[0x81, 0xfe, 0]).await.unwrap();
        assert!(timeout(Duration::from_millis(50), socket.next()).await.is_err(), "incomplete header");
        peer.write_all(&[126, 0, 0, 0, 0]).await.unwrap();
        peer.write_all(&[b'a'; 126]).await.unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap(), "a".repeat(126).as_bytes());
    }

    #[tokio::test]
    async fn reading_text_answers_control_frames() {
        let (mut peer, mut socket) = pair().await;
        // An independent wire fixture: fragmented UTF-8 text with a ping between fragments.
        for (opcode, byte) in [(0x01, b'o'), (0x89, b'x'), (0x80, b'k')] {
            peer.write_all(&[opcode, 0x81, 1, 2, 3, 4, byte ^ 1]).await.unwrap();
        }
        assert_eq!(socket.next().await.unwrap().unwrap(), &b"ok"[..]);
        let mut pong = [0; 3];
        peer.read_exact(&mut pong).await.unwrap();
        assert_eq!(pong, [0x8a, 1, b'x']);
        // Close code 1000 (0x03e8), masked with the first two key bytes.
        peer.write_all(&[0x88, 0x82, 1, 2, 3, 4, 0x02, 0xea]).await.unwrap();
        assert!(socket.next().await.unwrap().is_none());
        let mut close = [0; 4];
        peer.read_exact(&mut close).await.unwrap();
        assert_eq!(close, [0x88, 2, 0x03, 0xe8]);
    }
}
