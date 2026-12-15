use crate::crypto::{ct_eq, hmac_sha256};
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit, Nonce,
    aead::Aead,
};
use std::io::{Read, Write};

pub const DISCOVERY_PORT: u16 = 48720;
pub const STREAM_PORT: u16 = 48721;
pub const CURSOR_UDP_PORT: u16 = 48722;

pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

const MAGIC_DISCOVER: &[u8; 8] = b"DLK2DISC";
const MAGIC_OFFER: &[u8; 8] = b"DLK2OFFR";
const MAGIC_CURSOR_HELLO: &[u8; 8] = b"DLK2CHEL";

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MsgType {
    Hello = 1,
    AuthChallenge = 2,
    AuthResponse = 3,
    AuthResult = 4,
    DisplayReady = 5,
    VideoFrame = 6,
    CursorShape = 7,
    RequestKeyframe = 8,
    Ping = 9,
    Pong = 10,
    Disconnect = 11,
    DisplayConfig = 12,
}

impl MsgType {
    fn from_u8(v: u8) -> Result<Self, String> {
        match v {
            1 => Ok(Self::Hello),
            2 => Ok(Self::AuthChallenge),
            3 => Ok(Self::AuthResponse),
            4 => Ok(Self::AuthResult),
            5 => Ok(Self::DisplayReady),
            6 => Ok(Self::VideoFrame),
            7 => Ok(Self::CursorShape),
            8 => Ok(Self::RequestKeyframe),
            9 => Ok(Self::Ping),
            10 => Ok(Self::Pong),
            11 => Ok(Self::Disconnect),
            12 => Ok(Self::DisplayConfig),
            _ => Err(format!("unknown message type {v}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Hello {
        width: u32,
        height: u32,
        hz: u32,
        scale_pct: u32,
        hostname: String,
    },
    AuthChallenge {
        host_nonce: [u8; 32],
        has_paired_key: bool,
        host_name: String,
    },
    AuthResponse {
        /// 0 = paired master key, 1 = 6-digit PIN
        mode: u8,
        viewer_nonce: [u8; 32],
        viewer_proof: [u8; 32],
        cursor_udp_port: u16,
    },
    AuthResult {
        ok: bool,
        session_id: u32,
        host_proof: [u8; 32],
        error: String,
    },
    DisplayReady {
        width: u32,
        height: u32,
        hz: u32,
        bitrate_kbps: u32,
    },
    VideoFrame {
        timestamp_us: u64,
        keyframe: bool,
        data: Vec<u8>,
    },
    CursorShape {
        width: u32,
        height: u32,
        hot_x: i32,
        hot_y: i32,
        rgba: Vec<u8>,
    },
    RequestKeyframe,
    Ping {
        ts_us: u64,
    },
    Pong {
        ts_us: u64,
    },
    Disconnect,
    DisplayConfig {
        width: u32,
        height: u32,
        hz: u32,
    },
}

fn push_str(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len = bytes.len().min(255) as u16;
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(&bytes[..len as usize]);
}

struct CursorReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> CursorReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos + n > self.data.len() {
            return Err("unexpected EOF in message".into());
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn fixed32(&mut self) -> Result<[u8; 32], String> {
        Ok(self.take(32)?.try_into().unwrap())
    }
    fn string(&mut self) -> Result<String, String> {
        let len = self.u16()? as usize;
        let bytes = self.take(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
    fn rest(&mut self) -> &'a [u8] {
        let s = &self.data[self.pos..];
        self.pos = self.data.len();
        s
    }
}

impl Message {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        match self {
            Message::Hello { width, height, hz, scale_pct, hostname } => {
                out.push(MsgType::Hello as u8);
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
                out.extend_from_slice(&hz.to_le_bytes());
                out.extend_from_slice(&scale_pct.to_le_bytes());
                push_str(&mut out, hostname);
            }
            Message::AuthChallenge { host_nonce, has_paired_key, host_name } => {
                out.push(MsgType::AuthChallenge as u8);
                out.extend_from_slice(host_nonce);
                out.push(u8::from(*has_paired_key));
                push_str(&mut out, host_name);
            }
            Message::AuthResponse { mode, viewer_nonce, viewer_proof, cursor_udp_port } => {
                out.push(MsgType::AuthResponse as u8);
                out.push(*mode);
                out.extend_from_slice(viewer_nonce);
                out.extend_from_slice(viewer_proof);
                out.extend_from_slice(&cursor_udp_port.to_le_bytes());
            }
            Message::AuthResult { ok, session_id, host_proof, error } => {
                out.push(MsgType::AuthResult as u8);
                out.push(u8::from(*ok));
                out.extend_from_slice(&session_id.to_le_bytes());
                out.extend_from_slice(host_proof);
                push_str(&mut out, error);
            }
            Message::DisplayReady { width, height, hz, bitrate_kbps } => {
                out.push(MsgType::DisplayReady as u8);
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
                out.extend_from_slice(&hz.to_le_bytes());
                out.extend_from_slice(&bitrate_kbps.to_le_bytes());
            }
            Message::VideoFrame { timestamp_us, keyframe, data } => {
                out.reserve(10 + data.len());
                out.push(MsgType::VideoFrame as u8);
                out.extend_from_slice(&timestamp_us.to_le_bytes());
                out.push(u8::from(*keyframe));
                out.extend_from_slice(data);
            }
            Message::CursorShape { width, height, hot_x, hot_y, rgba } => {
                out.reserve(17 + rgba.len());
                out.push(MsgType::CursorShape as u8);
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
                out.extend_from_slice(&hot_x.to_le_bytes());
                out.extend_from_slice(&hot_y.to_le_bytes());
                out.extend_from_slice(rgba);
            }
            Message::RequestKeyframe => out.push(MsgType::RequestKeyframe as u8),
            Message::Ping { ts_us } => {
                out.push(MsgType::Ping as u8);
                out.extend_from_slice(&ts_us.to_le_bytes());
            }
            Message::Pong { ts_us } => {
                out.push(MsgType::Pong as u8);
                out.extend_from_slice(&ts_us.to_le_bytes());
            }
            Message::Disconnect => out.push(MsgType::Disconnect as u8),
            Message::DisplayConfig { width, height, hz } => {
                out.push(MsgType::DisplayConfig as u8);
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
                out.extend_from_slice(&hz.to_le_bytes());
            }
        }
        out
    }

    pub fn decode(raw: &[u8]) -> Result<Self, String> {
        let mut r = CursorReader::new(raw);
        let ty = MsgType::from_u8(r.u8()?)?;
        Ok(match ty {
            MsgType::Hello => Message::Hello {
                width: r.u32()?,
                height: r.u32()?,
                hz: r.u32()?,
                scale_pct: r.u32()?,
                hostname: r.string()?,
            },
            MsgType::AuthChallenge => Message::AuthChallenge {
                host_nonce: r.fixed32()?,
                has_paired_key: r.u8()? != 0,
                host_name: r.string()?,
            },
            MsgType::AuthResponse => Message::AuthResponse {
                mode: r.u8()?,
                viewer_nonce: r.fixed32()?,
                viewer_proof: r.fixed32()?,
                cursor_udp_port: r.u16()?,
            },
            MsgType::AuthResult => Message::AuthResult {
                ok: r.u8()? != 0,
                session_id: r.u32()?,
                host_proof: r.fixed32()?,
                error: r.string()?,
            },
            MsgType::DisplayReady => Message::DisplayReady {
                width: r.u32()?,
                height: r.u32()?,
                hz: r.u32()?,
                bitrate_kbps: r.u32()?,
            },
            MsgType::VideoFrame => Message::VideoFrame {
                timestamp_us: r.u64()?,
                keyframe: r.u8()? != 0,
                data: r.rest().to_vec(),
            },
            MsgType::CursorShape => {
                let width = r.u32()?;
                let height = r.u32()?;
                let hot_x = r.i32()?;
                let hot_y = r.i32()?;
                let rgba = r.rest().to_vec();
                let expected = (width as usize)
                    .checked_mul(height as usize)
                    .and_then(|v| v.checked_mul(4))
                    .ok_or("cursor size overflow")?;
                if rgba.len() != expected || width > 512 || height > 512 {
                    return Err("invalid cursor RGBA dimensions".into());
                }
                Message::CursorShape { width, height, hot_x, hot_y, rgba }
            }
            MsgType::RequestKeyframe => Message::RequestKeyframe,
            MsgType::Ping => Message::Ping { ts_us: r.u64()? },
            MsgType::Pong => Message::Pong { ts_us: r.u64()? },
            MsgType::Disconnect => Message::Disconnect,
            MsgType::DisplayConfig => Message::DisplayConfig {
                width: r.u32()?,
                height: r.u32()?,
                hz: r.u32()?,
            },
        })
    }
}

/// Plaintext frame I/O (used strictly for the pre-auth handshake).
pub fn write_plain_msg<W: Write>(w: &mut W, msg: &Message) -> Result<(), String> {
    let payload = msg.encode();
    if payload.len() > MAX_FRAME_BYTES {
        return Err("frame too large".into());
    }
    w.write_all(&(payload.len() as u32).to_le_bytes())
        .map_err(|e| format!("write len: {e}"))?;
    w.write_all(&payload).map_err(|e| format!("write body: {e}"))?;
    Ok(())
}

pub fn read_plain_msg<R: Read>(r: &mut R) -> Result<Message, String> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).map_err(|e| format!("read len: {e}"))?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(format!("invalid frame length {len}"));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).map_err(|e| format!("read body: {e}"))?;
    Message::decode(&buf)
}

/// Authenticated + encrypted message channel (ChaCha20-Poly1305 with monotonic counter nonces).
pub struct EncryptedSender {
    cipher: ChaCha20Poly1305,
    counter: u64,
}

impl EncryptedSender {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            cipher: ChaCha20Poly1305::new(key.into()),
            counter: 1,
        }
    }

    pub fn send<W: Write>(&mut self, w: &mut W, msg: &Message) -> Result<(), String> {
        let plain = msg.encode();
        if plain.len() > MAX_FRAME_BYTES {
            return Err("frame too large".into());
        }
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..12].copy_from_slice(&self.counter.to_le_bytes());
        self.counter = self.counter.checked_add(1).ok_or("nonce exhausted")?;

        let ct = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plain.as_slice())
            .map_err(|_| "encrypt failed".to_string())?;
        w.write_all(&(ct.len() as u32).to_le_bytes())
            .map_err(|e| format!("write len: {e}"))?;
        w.write_all(&ct).map_err(|e| format!("write ct: {e}"))?;
        Ok(())
    }
}

pub struct EncryptedReceiver {
    cipher: ChaCha20Poly1305,
    counter: u64,
}

impl EncryptedReceiver {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            cipher: ChaCha20Poly1305::new(key.into()),
            counter: 1,
        }
    }

    pub fn recv<R: Read>(&mut self, r: &mut R) -> Result<Message, String> {
        let mut len_buf = [0u8; 4];
        r.read_exact(&mut len_buf).map_err(|e| format!("read len: {e}"))?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if !(17..=MAX_FRAME_BYTES + 64).contains(&len) {
            return Err(format!("invalid encrypted frame length {len}"));
        }
        let mut ct = vec![0u8; len];
        r.read_exact(&mut ct).map_err(|e| format!("read ct: {e}"))?;

        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..12].copy_from_slice(&self.counter.to_le_bytes());
        self.counter = self.counter.checked_add(1).ok_or("nonce exhausted")?;

        let plain = self
            .cipher
            .decrypt(Nonce::from_slice(&nonce_bytes), ct.as_slice())
            .map_err(|_| "decrypt/auth failed".to_string())?;
        Message::decode(&plain)
    }
}

/// 28-byte authenticated UDP cursor position packet (latest-wins, zero head-of-line blocking).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorPacket {
    pub session_id: u32,
    pub seq: u32,
    pub x: i16,
    pub y: i16,
    pub visible: bool,
}

impl CursorPacket {
    pub const SIZE: usize = 28;

    pub fn encode(&self, cursor_key: &[u8; 32]) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..4].copy_from_slice(&self.session_id.to_le_bytes());
        out[4..8].copy_from_slice(&self.seq.to_le_bytes());
        out[8..10].copy_from_slice(&self.x.to_le_bytes());
        out[10..12].copy_from_slice(&self.y.to_le_bytes());
        out[12] = u8::from(self.visible);
        let mac = hmac_sha256(cursor_key, &[&out[0..16]]);
        out[16..28].copy_from_slice(&mac[0..12]);
        out
    }

    pub fn decode(bytes: &[u8], cursor_key: &[u8; 32], expected_session: u32) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let mac = hmac_sha256(cursor_key, &[&bytes[0..16]]);
        if !ct_eq(&bytes[16..28], &mac[0..12]) {
            return None;
        }
        let session_id = u32::from_le_bytes(bytes[0..4].try_into().ok()?);
        if session_id != expected_session {
            return None;
        }
        Some(Self {
            session_id,
            seq: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            x: i16::from_le_bytes(bytes[8..10].try_into().ok()?),
            y: i16::from_le_bytes(bytes[10..12].try_into().ok()?),
            visible: bytes[12] != 0,
        })
    }
}

/// LAN UDP auto-discovery packet helpers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveryOffer {
    pub stream_port: u16,
    pub paired: bool,
    pub host_name: String,
}

pub fn encode_discover_probe() -> Vec<u8> {
    MAGIC_DISCOVER.to_vec()
}

pub fn is_discover_probe(buf: &[u8]) -> bool {
    buf.len() >= MAGIC_DISCOVER.len() && &buf[..MAGIC_DISCOVER.len()] == MAGIC_DISCOVER
}

pub fn encode_discover_offer(offer: &DiscoveryOffer) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(MAGIC_OFFER);
    out.extend_from_slice(&offer.stream_port.to_le_bytes());
    out.push(u8::from(offer.paired));
    push_str(&mut out, &offer.host_name);
    out
}

pub fn decode_discover_offer(buf: &[u8]) -> Option<DiscoveryOffer> {
    if buf.len() < MAGIC_OFFER.len() + 5 || &buf[..MAGIC_OFFER.len()] != MAGIC_OFFER {
        return None;
    }
    let mut r = CursorReader::new(&buf[MAGIC_OFFER.len()..]);
    let stream_port = r.u16().ok()?;
    let paired = r.u8().ok()? != 0;
    let host_name = r.string().ok()?;
    Some(DiscoveryOffer { stream_port, paired, host_name })
}

/// 12-byte UDP hole-punch packet sent by Viewer to Host port 48722 so stateful firewalls allow cursor UDP.
pub fn encode_cursor_hello(session_id: u32) -> [u8; 12] {
    let mut out = [0u8; 12];
    out[0..8].copy_from_slice(MAGIC_CURSOR_HELLO);
    out[8..12].copy_from_slice(&session_id.to_le_bytes());
    out
}

pub fn decode_cursor_hello(buf: &[u8]) -> Option<u32> {
    if buf.len() == 12 && &buf[0..8] == MAGIC_CURSOR_HELLO {
        Some(u32::from_le_bytes(buf[8..12].try_into().ok()?))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::random_bytes;
    use std::io::Cursor;

    #[test]
    fn encrypted_stream_roundtrip_and_tamper() {
        let key = random_bytes::<32>();
        let mut tx = EncryptedSender::new(&key);
        let mut rx = EncryptedReceiver::new(&key);

        let msgs = vec![
            Message::DisplayReady { width: 1920, height: 1080, hz: 120, bitrate_kbps: 16000 },
            Message::VideoFrame { timestamp_us: 123456, keyframe: true, data: vec![0, 0, 0, 1, 0x67, 0x42] },
            Message::CursorShape { width: 2, height: 2, hot_x: 0, hot_y: 0, rgba: vec![255; 16] },
            Message::Ping { ts_us: 999 },
        ];

        let mut wire = Vec::new();
        for m in &msgs {
            tx.send(&mut wire, m).unwrap();
        }
        let mut cur = Cursor::new(wire.clone());
        for expected in &msgs {
            let got = rx.recv(&mut cur).unwrap();
            assert_eq!(&got, expected);
        }

        // Flip 1 bit in ciphertext -> must fail auth
        wire[10] ^= 0x01;
        let mut rx2 = EncryptedReceiver::new(&key);
        let mut cur2 = Cursor::new(wire);
        assert!(rx2.recv(&mut cur2).is_err());
    }

    #[test]
    fn cursor_udp_packet_auth() {
        let key = random_bytes::<32>();
        let pkt = CursorPacket { session_id: 42, seq: 7, x: 1024, y: 512, visible: true };
        let mut raw = pkt.encode(&key);
        assert_eq!(CursorPacket::decode(&raw, &key, 42), Some(pkt));
        assert_eq!(CursorPacket::decode(&raw, &key, 99), None);
        raw[9] ^= 0xFF;
        assert_eq!(CursorPacket::decode(&raw, &key, 42), None);
    }

    #[test]
    fn discovery_roundtrip() {
        assert!(is_discover_probe(&encode_discover_probe()));
        assert!(!is_discover_probe(b"BAD"));
        let offer = DiscoveryOffer {
            stream_port: STREAM_PORT,
            paired: true,
            host_name: "RTX3060-PC".into(),
        };
        let enc = encode_discover_offer(&offer);
        assert_eq!(decode_discover_offer(&enc), Some(offer));
        assert_eq!(decode_discover_offer(b"short"), None);

        let hello = encode_cursor_hello(0xDEADBEEF);
        assert_eq!(decode_cursor_hello(&hello), Some(0xDEADBEEF));
        assert_eq!(decode_cursor_hello(&hello[..8]), None);
    }

    #[test]
    fn display_config_and_malformed_cursor_bounds() {
        let cfg = Message::DisplayConfig { width: 2560, height: 1440, hz: 120 };
        assert_eq!(Message::decode(&cfg.encode()).unwrap(), cfg);

        // Oversized cursor shape (513x1) must be rejected
        let bad = Message::CursorShape {
            width: 513,
            height: 1,
            hot_x: 0,
            hot_y: 0,
            rgba: vec![0; 513 * 4],
        };
        assert!(Message::decode(&bad.encode()).is_err());

        // Truncated cursor UDP packet must be rejected
        let key = random_bytes::<32>();
        assert_eq!(CursorPacket::decode(&[0u8; 10], &key, 1), None);
    }
}
