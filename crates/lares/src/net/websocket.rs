//! Native RFC 6455 text connections for the Home Assistant and Lares links.
use std::{
    fs::File,
    io::{self, Read},
};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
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
    stream: BufReader<OwnedReadHalf>,
    expect_mask: bool,
    partial: Option<Vec<u8>>,
}

pub(super) struct Writer {
    stream: OwnedWriteHalf,
    entropy: Option<File>,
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
        let entropy = client.then(|| File::open("/dev/urandom")).transpose()?;
        Ok(Self {
            reader: Reader { stream: BufReader::new(read), expect_mask: !client, partial: None },
            writer: Writer { stream: write, entropy },
        })
    }

    pub async fn connect(authority: &str, path: &str) -> io::Result<Self> {
        if !path.starts_with('/') || !authority.bytes().chain(path.bytes()).all(|b| b.is_ascii_graphic()) {
            return Err(invalid("invalid WebSocket address"));
        }
        let mut socket = Self::split(TcpStream::connect(authority).await?, true)?;
        let mut nonce = [0; 16];
        socket.writer.entropy.as_mut().expect("client entropy").read_exact(&mut nonce)?;
        let key = base64(&nonce);
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        socket.writer.stream.write_all(request.as_bytes()).await?;
        let response = socket.reader.header().await?;
        let mut lines = response.lines();
        let status = lines.next().unwrap_or_default().split_whitespace().nth(1);
        if status != Some("101")
            || !upgrade(&response)
            || header(&response, "Sec-WebSocket-Accept") != Some(accept(&key).as_str())
            || header(&response, "Sec-WebSocket-Extensions").is_some()
            || header(&response, "Sec-WebSocket-Protocol").is_some()
        {
            return Err(invalid("WebSocket upgrade rejected"));
        }
        Ok(socket)
    }

    #[cfg(feature = "server")]
    pub async fn accept(stream: TcpStream) -> io::Result<Self> {
        Self::accept_at(stream, "/lights").await
    }

    #[cfg(feature = "server")]
    pub async fn accept_at(stream: TcpStream, path: &str) -> io::Result<Self> {
        let mut socket = Self::split(stream, false)?;
        let request = socket.reader.header().await?;
        if request.lines().next() != Some(format!("GET {path} HTTP/1.1").as_str())
            || !upgrade(&request)
            || header(&request, "Sec-WebSocket-Version") != Some("13")
            || header(&request, "Origin").is_some()
        {
            return Err(invalid("invalid Lares WebSocket upgrade"));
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
    pub async fn text(&mut self) -> io::Result<String> {
        loop {
            match self.reader.message().await? {
                Message::Text(text) => return Ok(text),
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
        while bytes.len() < MAX_HEADER {
            let available = self.stream.fill_buf().await?;
            if available.is_empty() {
                return Err(invalid("incomplete WebSocket handshake"));
            }
            let length = available.iter().position(|&b| b == b'\n').map_or(available.len(), |at| at + 1);
            if bytes.len() + length > MAX_HEADER {
                break;
            }
            bytes.extend_from_slice(&available[..length]);
            self.stream.consume(length);
            if bytes.ends_with(b"\r\n\r\n") {
                return String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
            }
        }
        Err(invalid("WebSocket handshake too large"))
    }

    pub async fn message(&mut self) -> io::Result<Message> {
        loop {
            let flags = self.stream.read_u8().await?;
            let size = self.stream.read_u8().await?;
            let finished = flags & 0x80 != 0;
            let opcode = flags & 0x0f;
            let masked = size & 0x80 != 0;
            if flags & 0x70 != 0 || masked != self.expect_mask || (opcode >= 8 && (!finished || size & 127 > 125)) {
                return Err(invalid("invalid WebSocket frame"));
            }
            let length = match size & 127 {
                126 => u64::from(self.stream.read_u16().await?),
                127 => self.stream.read_u64().await?,
                small => u64::from(small),
            };
            let partial_len = self.partial.as_ref().map_or(0, Vec::len);
            if length > MAX_MESSAGE as u64 || opcode < 8 && partial_len + length as usize > MAX_MESSAGE {
                return Err(invalid("WebSocket message too large"));
            }
            let mut mask = [0; 4];
            if masked {
                self.stream.read_exact(&mut mask).await?;
            }
            let mut payload = vec![0; length as usize];
            self.stream.read_exact(&mut payload).await?;
            if masked {
                mask_bytes(&mut payload, mask);
            }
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
    pub async fn frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let masked = if self.entropy.is_some() { 0x80 } else { 0 };
        let mut bytes = Vec::with_capacity(14 + payload.len());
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
        self.stream.write_all(&bytes).await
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

    #[test]
    fn handshake_matches_rfc_challenge() {
        assert_eq!(accept("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }
}
