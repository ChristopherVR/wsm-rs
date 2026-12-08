use bytes::{Buf, BufMut, BytesMut};
use thiserror::Error;
use tokio_util::codec::{Decoder, Encoder};

use crate::messages::{Channel, WsmMessage};

pub const PROTOCOL_MAGIC: [u8; 4] = *b"WSM1";
pub const PROTOCOL_VERSION: u8 = 1;
pub const HEADER_SIZE: usize = 20;
/// 64 MiB max single frame (supports 4K uncompressed surfaces or large clipboard images).
pub const MAX_FRAME_PAYLOAD: usize = 64 * 1024 * 1024;
/// Automatically LZ4-compress payloads larger than this threshold.
pub const LZ4_COMPRESS_THRESHOLD: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameFlags(pub u8);

impl FrameFlags {
    pub const NONE: Self = Self(0);
    pub const LZ4_COMPRESSED: Self = Self(1 << 0);

    pub fn is_compressed(self) -> bool {
        (self.0 & Self::LZ4_COMPRESSED.0) != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub version: u8,
    pub flags: FrameFlags,
    pub channel: Channel,
    pub stream_id: u32,
    pub crc32: u32,
    pub payload_len: u32,
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("invalid frame magic: {0:?}")]
    InvalidMagic([u8; 4]),
    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u8),
    #[error("unknown channel id: {0}")]
    UnknownChannel(u16),
    #[error("frame payload too large: {0} bytes (max {MAX_FRAME_PAYLOAD})")]
    PayloadTooLarge(usize),
    #[error("CRC32 checksum mismatch: expected {expected:#010x}, got {actual:#010x}")]
    ChecksumMismatch { expected: u32, actual: u32 },
    #[error("LZ4 decompression failed: {0}")]
    DecompressionFailed(String),
    #[error("serialization error: {0}")]
    Serialization(#[from] bincode::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Encode a `WsmMessage` into a complete framed byte buffer with CRC32 and optional LZ4 compression.
pub fn encode_message(
    stream_id: u32,
    msg: &WsmMessage,
    dst: &mut BytesMut,
) -> Result<(), ProtocolError> {
    let raw = bincode::serialize(msg)?;
    let (flags, payload) = if raw.len() >= LZ4_COMPRESS_THRESHOLD {
        let compressed = lz4_flex::compress_prepend_size(&raw);
        if compressed.len() < raw.len() {
            (FrameFlags::LZ4_COMPRESSED, compressed)
        } else {
            (FrameFlags::NONE, raw)
        }
    } else {
        (FrameFlags::NONE, raw)
    };

    if payload.len() > MAX_FRAME_PAYLOAD {
        return Err(ProtocolError::PayloadTooLarge(payload.len()));
    }

    let crc = crc32fast::hash(&payload);
    dst.reserve(HEADER_SIZE + payload.len());
    dst.put_slice(&PROTOCOL_MAGIC);
    dst.put_u8(PROTOCOL_VERSION);
    dst.put_u8(flags.0);
    dst.put_u16(msg.channel() as u16);
    dst.put_u32(stream_id);
    dst.put_u32(crc);
    dst.put_u32(payload.len() as u32);
    dst.put_slice(&payload);
    Ok(())
}

/// Decode a single complete frame from `src`, returning `Ok(None)` if more bytes are needed.
pub fn decode_message(src: &mut BytesMut) -> Result<Option<(FrameHeader, WsmMessage)>, ProtocolError> {
    if src.len() < HEADER_SIZE {
        return Ok(None);
    }

    let mut magic = [0u8; 4];
    magic.copy_from_slice(&src[0..4]);
    if magic != PROTOCOL_MAGIC {
        return Err(ProtocolError::InvalidMagic(magic));
    }

    let version = src[4];
    if version != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(version));
    }

    let flags = FrameFlags(src[5]);
    let channel_raw = u16::from_be_bytes([src[6], src[7]]);
    let channel = Channel::try_from(channel_raw).map_err(ProtocolError::UnknownChannel)?;
    let stream_id = u32::from_be_bytes([src[8], src[9], src[10], src[11]]);
    let crc32 = u32::from_be_bytes([src[12], src[13], src[14], src[15]]);
    let payload_len = u32::from_be_bytes([src[16], src[17], src[18], src[19]]) as usize;

    if payload_len > MAX_FRAME_PAYLOAD {
        return Err(ProtocolError::PayloadTooLarge(payload_len));
    }

    let total_len = HEADER_SIZE + payload_len;
    if src.len() < total_len {
        src.reserve(total_len - src.len());
        return Ok(None);
    }

    src.advance(HEADER_SIZE);
    let payload = src.split_to(payload_len);

    let actual_crc = crc32fast::hash(&payload);
    if actual_crc != crc32 {
        return Err(ProtocolError::ChecksumMismatch {
            expected: crc32,
            actual: actual_crc,
        });
    }

    let message: WsmMessage = if flags.is_compressed() {
        let decompressed = lz4_flex::decompress_size_prepended(&payload)
            .map_err(|e| ProtocolError::DecompressionFailed(e.to_string()))?;
        bincode::deserialize(&decompressed)?
    } else {
        bincode::deserialize(&payload)?
    };

    let header = FrameHeader {
        version,
        flags,
        channel,
        stream_id,
        crc32,
        payload_len: payload_len as u32,
    };

    Ok(Some((header, message)))
}

/// Tokio `Framed` codec for async multiplexed WSM transport streams.
#[derive(Debug, Default, Clone)]
pub struct WsmCodec;

impl Encoder<(u32, WsmMessage)> for WsmCodec {
    type Error = ProtocolError;

    fn encode(&mut self, item: (u32, WsmMessage), dst: &mut BytesMut) -> Result<(), Self::Error> {
        encode_message(item.0, &item.1, dst)
    }
}

impl Decoder for WsmCodec {
    type Item = (FrameHeader, WsmMessage);
    type Error = ProtocolError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        decode_message(src)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::*;

    #[test]
    fn roundtrip_small_uncompressed_message() {
        let msg = WsmMessage::Control(ControlMessage::Ping {
            seq: 42,
            timestamp_ns: 123_456_789,
        });
        let mut buf = BytesMut::new();
        encode_message(7, &msg, &mut buf).unwrap();

        let (hdr, decoded) = decode_message(&mut buf).unwrap().unwrap();
        assert_eq!(hdr.stream_id, 7);
        assert_eq!(hdr.channel, Channel::Control);
        assert!(!hdr.flags.is_compressed());
        assert_eq!(decoded, msg);
        assert!(buf.is_empty());
    }

    #[test]
    fn roundtrip_large_lz4_compressed_surface_tiles() {
        let pixels = vec![0xABu8; 64 * 64 * 4]; // highly compressible tile
        let msg = WsmMessage::Compositor(CompositorMessage::SurfaceTilesCommit {
            window_id: 1,
            frame_seq: 99,
            surface_width: 1920,
            surface_height: 1080,
            format: PixelFormat::Bgra8Unorm,
            tile_size: 64,
            tiles: vec![SurfaceTile {
                tile_x: 0,
                tile_y: 0,
                width: 64,
                height: 64,
                pixels,
            }],
            capture_timestamp_ns: 999,
        });

        let mut buf = BytesMut::new();
        encode_message(1, &msg, &mut buf).unwrap();
        // Compressed size should be dramatically smaller than 16 KiB
        assert!(buf.len() < 1024, "expected LZ4 compression, got {} bytes", buf.len());

        let (hdr, decoded) = decode_message(&mut buf).unwrap().unwrap();
        assert!(hdr.flags.is_compressed());
        assert_eq!(hdr.channel, Channel::Compositor);
        assert_eq!(decoded, msg);
    }

    #[test]
    fn detects_corrupted_crc() {
        let msg = WsmMessage::Clipboard(ClipboardMessage::RequestSync);
        let mut buf = BytesMut::new();
        encode_message(0, &msg, &mut buf).unwrap();
        let last = buf.len() - 1;
        buf[last] ^= 0xFF;

        let err = decode_message(&mut buf).unwrap_err();
        assert!(matches!(err, ProtocolError::ChecksumMismatch { .. }));
    }

    #[test]
    fn partial_frame_returns_none_until_complete() {
        let msg = WsmMessage::Control(ControlMessage::ListAppsRequest);
        let mut full = BytesMut::new();
        encode_message(1, &msg, &mut full).unwrap();

        let mut partial = full.split_to(HEADER_SIZE - 2);
        assert!(decode_message(&mut partial).unwrap().is_none());
        partial.unsplit(full);
        let (_, decoded) = decode_message(&mut partial).unwrap().unwrap();
        assert_eq!(decoded, msg);
    }
}
