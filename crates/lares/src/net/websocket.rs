//! Native RFC 6455 text connections for the Home Assistant and Lares links.
use serde::Serialize;
#[cfg(feature = "server")]
use serde::de::DeserializeOwned;
use std::{
    fs::File,
    io::{self, Read},
};
#[cfg(feature = "server")]
use subtle::ConstantTimeEq as _;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader},
    net::TcpStream,
};
#[cfg(feature = "client")]
use {
    std::sync::{Arc, LazyLock},
    tokio::io::split,
    tokio_rustls::{
        TlsConnector,
        rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
    },
};

const MAX_HEADER: usize = 8192;
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) struct Socket {
    pub reader: Reader,
    pub writer: Writer,
}

pub(super) struct Reader {
    stream: BufReader<Box<dyn AsyncRead + Send + Unpin>>,
    expect_mask: bool,
    partial: Option<Vec<u8>>,
    frame: Vec<u8>,
}

pub(super) struct Writer {
    stream: Box<dyn AsyncWrite + Send + Unpin>,
    entropy: Option<File>,
    buffer: Vec<u8>,
}

pub(super) enum Message {
    Text(String),
    Ping(Vec<u8>),
    Pong,
    Close(Vec<u8>),
}

impl Socket {
    fn split(stream: TcpStream, client: bool) -> io::Result<Self> {
        stream.set_nodelay(true)?;
        let (read, write) = stream.into_split();
        Self::from_halves(read, write, client)
    }

    fn from_halves(
        read: impl AsyncRead + Send + Unpin + 'static,
        write: impl AsyncWrite + Send + Unpin + 'static,
        client: bool,
    ) -> io::Result<Self> {
        let entropy = client.then(|| File::open("/dev/urandom")).transpose()?;
        Ok(Self {
            reader: Reader {
                stream: BufReader::new(Box::new(read)),
                expect_mask: !client,
                partial: None,
                frame: Vec::new(),
            },
            writer: Writer { stream: Box::new(write), entropy, buffer: Vec::new() },
        })
    }

    #[cfg(feature = "server")]
    pub async fn connect(authority: &str, path: &str) -> io::Result<Self> {
        Self::connect_at(authority, path, None).await
    }

    pub async fn connect_at(authority: &str, path: &str, token: Option<&str>) -> io::Result<Self> {
        Self::split(TcpStream::connect(authority).await?, true)?.upgrade(authority, path, token).await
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
        let (read, write) = split(TLS.connect(name, stream).await?);
        Self::from_halves(read, write, true)?.upgrade(authority, path, token).await
    }

    async fn upgrade(mut self, authority: &str, path: &str, token: Option<&str>) -> io::Result<Self> {
        if !path.starts_with('/') || !authority.bytes().chain(path.bytes()).all(|b| b.is_ascii_graphic()) {
            return Err(invalid("invalid WebSocket address"));
        }
        let mut nonce = [0; 16];
        self.writer.entropy.as_mut().expect("client entropy").read_exact(&mut nonce)?;
        let key = base64(&nonce);
        let authorization = token.map_or_else(String::new, |token| format!("Authorization: Bearer {token}\r\n"));
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n{authorization}\r\n"
        );
        self.writer.stream.write_all(request.as_bytes()).await?;
        self.writer.stream.flush().await?;
        let response = self.reader.header().await?;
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
            || header(&response, "Sec-WebSocket-Accept") != Some(accept(&key).as_str())
            || header(&response, "Sec-WebSocket-Extensions").is_some()
            || header(&response, "Sec-WebSocket-Protocol").is_some()
        {
            return Err(invalid("WebSocket upgrade rejected"));
        }
        Ok(self)
    }

    #[cfg(feature = "server")]
    pub async fn accept_at(stream: TcpStream, path: &str, token: Option<&str>) -> io::Result<Self> {
        let mut socket = Self::split(stream, false)?;
        let request = socket.reader.header().await?;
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
                socket.writer.stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n").await?;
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
            accept(key)
        );
        socket.writer.stream.write_all(reply.as_bytes()).await?;
        Ok(socket)
    }

    #[cfg(feature = "server")]
    pub async fn json<T: DeserializeOwned>(&mut self) -> io::Result<T> {
        loop {
            match self.reader.message().await? {
                Message::Text(text) => return Ok(serde_json::from_str(&text)?),
                Message::Ping(data) => self.writer.frame(10, &data).await?,
                Message::Pong => {}
                Message::Close(data) => {
                    self.writer.frame(8, &data).await?;
                    return Err(io::Error::from(io::ErrorKind::ConnectionAborted));
                }
            }
        }
    }
}

impl Reader {
    async fn header(&mut self) -> io::Result<String> {
        let mut bytes = Vec::new();
        let mut stream = (&mut self.stream).take(MAX_HEADER as u64);
        while stream.read_until(b'\n', &mut bytes).await? > 0 {
            if bytes.ends_with(b"\r\n\r\n") {
                return String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
            }
        }
        Err(invalid(if stream.limit() == 0 {
            "WebSocket handshake too large"
        } else {
            "incomplete WebSocket handshake"
        }))
    }

    // Every byte consumed from the stream is kept across a cancelled read.
    async fn fill(&mut self, length: usize) -> io::Result<()> {
        while self.frame.len() < length {
            let bytes = self.stream.fill_buf().await?;
            if bytes.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let count = bytes.len().min(length - self.frame.len());
            self.frame.extend_from_slice(&bytes[..count]);
            self.stream.consume(count);
        }
        Ok(())
    }

    pub async fn message(&mut self) -> io::Result<Message> {
        loop {
            self.fill(2).await?;
            let flags = self.frame[0];
            let size = self.frame[1];
            let finished = flags & 0x80 != 0;
            let opcode = flags & 0x0f;
            let masked = size & 0x80 != 0;
            if flags & 0x70 != 0 || masked != self.expect_mask || (opcode >= 8 && (!finished || size & 127 > 125)) {
                return Err(invalid("invalid WebSocket frame"));
            }
            let (header, inline_length) = match size & 127 {
                126 => (4, 0),
                127 => (10, 0),
                small => (2, u64::from(small)),
            };
            self.fill(header).await?;
            let length =
                self.frame[2..header].iter().fold(inline_length, |value, &byte| (value << 8) | u64::from(byte));
            let partial_len = self.partial.as_ref().map_or(0, Vec::len);
            if length > MAX_MESSAGE as u64 || opcode < 8 && partial_len + length as usize > MAX_MESSAGE {
                return Err(invalid("WebSocket message too large"));
            }
            let payload_start = header + if masked { 4 } else { 0 };
            self.fill(payload_start + length as usize).await?;
            let mut payload = self.frame.split_off(payload_start);
            if masked {
                mask_bytes(&mut payload, self.frame[header..payload_start].try_into().expect("frame mask"));
            }
            self.frame.clear();
            match opcode {
                0 => {
                    let partial = self.partial.as_mut().ok_or_else(|| invalid("unexpected WebSocket continuation"))?;
                    partial.extend(payload);
                    if finished {
                        return text(self.partial.take().expect("message in progress"));
                    }
                }
                1 if self.partial.is_none() => {
                    if finished {
                        return text(payload);
                    }
                    self.partial = Some(payload);
                }
                8 if length != 1 => return Ok(Message::Close(payload)),
                9 => return Ok(Message::Ping(payload)),
                10 => return Ok(Message::Pong),
                _ => return Err(invalid("unsupported WebSocket frame")),
            }
        }
    }
}

impl Writer {
    pub async fn json(&mut self, value: &(impl Serialize + Sync)) -> io::Result<()> {
        self.frame(1, &serde_json::to_vec(value)?).await
    }

    pub async fn frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let masked = if self.entropy.is_some() { 0x80 } else { 0 };
        let bytes = &mut self.buffer;
        bytes.clear();
        bytes.reserve(14 + payload.len());
        bytes.push(0x80 | opcode);
        match payload.len() {
            length @ 0..=125 => bytes.push(masked | length as u8),
            length @ 126..=65535 => {
                bytes.push(masked | 0x7e);
                bytes.extend((length as u16).to_be_bytes());
            }
            length => {
                bytes.push(masked | 127);
                bytes.extend((length as u64).to_be_bytes());
            }
        }
        if let Some(entropy) = &mut self.entropy {
            let mut mask = [0; 4];
            entropy.read_exact(&mut mask)?;
            bytes.extend(mask);
            let start = bytes.len();
            bytes.extend(payload);
            mask_bytes(&mut bytes[start..], mask);
        } else {
            bytes.extend(payload);
        }
        self.stream.write_all(bytes).await?;
        self.stream.flush().await
    }
}

fn text(payload: Vec<u8>) -> io::Result<Message> {
    String::from_utf8(payload).map(Message::Text).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn mask_bytes(payload: &mut [u8], mask: [u8; 4]) {
    for (byte, mask) in payload.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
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

fn accept(key: &str) -> String {
    base64(&sha1(format!("{key}{GUID}").as_bytes()))
}

fn base64(data: &[u8]) -> String {
    let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let word = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or_default()) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or_default());
        for i in 0..4 {
            output.push(if i <= chunk.len() { char::from(table[((word >> (18 - i * 6)) & 63) as usize]) } else { '=' });
        }
    }
    output
}

// SHA-1 is part of the RFC 6455 challenge response, not used for authentication.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut padded = data.to_vec();
    padded.push(0x80);
    padded.resize((padded.len() + 8).next_multiple_of(64) - 8, 0);
    padded.extend((data.len() as u64 * 8).to_be_bytes());
    let mut hash = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476, 0xc3d2_e1f0];
    for block in padded.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = hash;
        for (i, word) in words.into_iter().enumerate() {
            let (function, constant) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let sum = a.rotate_left(5).wrapping_add(function).wrapping_add(e).wrapping_add(constant).wrapping_add(word);
            [a, b, c, d, e] = [sum, a, b.rotate_left(30), c, d];
        }
        for (value, next) in hash.iter_mut().zip([a, b, c, d, e]) {
            *value = value.wrapping_add(next);
        }
    }
    let mut output = [0; 20];
    for (bytes, word) in output.as_chunks_mut::<4>().0.iter_mut().zip(hash) {
        *bytes = word.to_be_bytes();
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;
    use tokio::io::{duplex, split};

    #[tokio::test]
    async fn partial_frame() {
        let (mut peer, stream) = duplex(256);
        let (read, write) = split(stream);
        let mut reader = Socket::from_halves(read, write, true).unwrap().reader;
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

    #[test]
    fn websocket_handshake() {
        assert_eq!(accept("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }
}
