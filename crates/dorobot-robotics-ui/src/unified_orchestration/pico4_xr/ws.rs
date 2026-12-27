//! Minimal RFC 6455 WebSocket frame decoder/writer over async TLS streams.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use sha1::{Digest, Sha1};
use std::io;
use tokio::io::{AsyncWrite, AsyncWriteExt};

pub const MAX_WS_PAYLOAD_BYTES: usize = 256 * 1024;
const MAX_CONTROL_PAYLOAD: usize = 125;
const MAX_RX_BUFFER: usize = MAX_WS_PAYLOAD_BYTES * 2 + 128;
const WS_MAGIC_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub const OP_CONT: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsIncoming {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

pub fn ws_accept_key(sec_websocket_key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(sec_websocket_key.trim().as_bytes());
    hasher.update(WS_MAGIC_GUID.as_bytes());
    STANDARD.encode(hasher.finalize())
}

/// Stateful, cancel-safe RFC 6455 client-to-server frame decoder.
///
/// Persists unread bytes and any in-progress fragmented text message across
/// `tokio::select!` iterations and interleaved Ping/Pong control frames.
#[derive(Default)]
pub struct WsFrameDecoder {
    rx_buf: Vec<u8>,
    frag_buf: Option<Vec<u8>>,
}

impl WsFrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.rx_buf.len().saturating_add(bytes.len()) > MAX_RX_BUFFER {
            return Err("websocket receive buffer limit exceeded".into());
        }
        self.rx_buf.extend_from_slice(bytes);
        Ok(())
    }

    pub fn next_frame(&mut self) -> Result<Option<WsIncoming>, String> {
        loop {
            if self.rx_buf.len() < 2 {
                return Ok(None);
            }
            let b0 = self.rx_buf[0];
            let b1 = self.rx_buf[1];
            if (b0 & 0x70) != 0 {
                return Err("websocket reserved bits must be zero".into());
            }
            let fin = (b0 & 0x80) != 0;
            let opcode = b0 & 0x0F;
            let is_control = (opcode & 0x08) != 0;
            let masked = (b1 & 0x80) != 0;
            if !masked {
                return Err("client websocket frame must be masked".into());
            }

            let len_code = b1 & 0x7F;
            let (hdr_len, payload_len) = if len_code < 126 {
                (2usize, u64::from(len_code))
            } else if len_code == 126 {
                if self.rx_buf.len() < 4 {
                    return Ok(None);
                }
                let ext = [self.rx_buf[2], self.rx_buf[3]];
                (4usize, u64::from(u16::from_be_bytes(ext)))
            } else {
                if self.rx_buf.len() < 10 {
                    return Ok(None);
                }
                let ext: [u8; 8] = self.rx_buf[2..10].try_into().unwrap();
                (10usize, u64::from_be_bytes(ext))
            };

            if is_control {
                if !fin {
                    return Err("fragmented websocket control frame is forbidden".into());
                }
                if payload_len > MAX_CONTROL_PAYLOAD as u64 {
                    return Err("websocket control frame payload exceeds 125 bytes".into());
                }
            }
            if payload_len > MAX_WS_PAYLOAD_BYTES as u64 {
                return Err("websocket payload exceeds 256 KiB cap".into());
            }

            let payload_len_usize = payload_len as usize;
            let frame_len = hdr_len
                .checked_add(4)
                .and_then(|n| n.checked_add(payload_len_usize))
                .ok_or_else(|| "websocket frame length overflow".to_string())?;
            if self.rx_buf.len() < frame_len {
                return Ok(None);
            }

            let mask: [u8; 4] = self.rx_buf[hdr_len..hdr_len + 4].try_into().unwrap();
            let mut data = self.rx_buf[hdr_len + 4..frame_len].to_vec();
            self.rx_buf.drain(..frame_len);
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }

            match opcode {
                // RFC 6455 §5.4: control frames may appear between fragments and MUST NOT disturb frag_buf.
                OP_CLOSE => return Ok(Some(WsIncoming::Close)),
                OP_PING => return Ok(Some(WsIncoming::Ping(data))),
                OP_PONG => return Ok(Some(WsIncoming::Pong(data))),
                OP_TEXT => {
                    if self.frag_buf.is_some() {
                        return Err("unexpected data frame during fragmented message".into());
                    }
                    if fin {
                        let s = String::from_utf8(data)
                            .map_err(|_| "invalid UTF-8 in websocket text frame".to_string())?;
                        return Ok(Some(WsIncoming::Text(s)));
                    }
                    self.frag_buf = Some(data);
                }
                OP_CONT => {
                    let Some(mut acc) = self.frag_buf.take() else {
                        return Err("unexpected continuation frame".into());
                    };
                    if acc.len().saturating_add(data.len()) > MAX_WS_PAYLOAD_BYTES {
                        return Err("fragmented websocket message exceeds 256 KiB cap".into());
                    }
                    acc.extend_from_slice(&data);
                    if fin {
                        let s = String::from_utf8(acc)
                            .map_err(|_| "invalid UTF-8 in fragmented websocket text".to_string())?;
                        return Ok(Some(WsIncoming::Text(s)));
                    }
                    self.frag_buf = Some(acc);
                }
                OP_BINARY => {
                    if self.frag_buf.is_some() || !fin {
                        return Err("unexpected binary frame during fragmentation".into());
                    }
                    // Ignore unfragmented client binary frames safely.
                }
                _ => {
                    return Err(format!("unsupported websocket opcode: {opcode:#x}"));
                }
            }
        }
    }
}

/// Write one unmasked server-to-client RFC 6455 frame and flush.
pub async fn write_ws_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
) -> io::Result<()> {
    let mut hdr = [0u8; 10];
    hdr[0] = 0x80 | (opcode & 0x0F);
    let len = payload.len();
    let hdr_len = if len <= 125 {
        hdr[1] = len as u8;
        2
    } else if len <= u16::MAX as usize {
        hdr[1] = 126;
        let b = (len as u16).to_be_bytes();
        hdr[2] = b[0];
        hdr[3] = b[1];
        4
    } else {
        hdr[1] = 127;
        let b = (len as u64).to_be_bytes();
        hdr[2..10].copy_from_slice(&b);
        10
    };
    writer.write_all(&hdr[..hdr_len]).await?;
    if len > 0 {
        writer.write_all(payload).await?;
    }
    writer.flush().await
}
