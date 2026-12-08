//! # wsm-proto
//!
//! High-throughput, multiplexed binary wire protocol between the WSM host daemon
//! (Windows / Linux) and the macOS guest agent (`wsm-agent`).
//!
//! ## Wire Frame Format (20-byte header)
//! ```text
//! +--------+---------+-------+-----------+------------+----------+---------+
//! | Magic  | Version | Flags | Channel   | Stream ID  | CRC32    | Length  |
//! | 4 B    | 1 B     | 1 B   | 2 B (u16) | 4 B (u32)  | 4 B(u32) | 4 B(u32)|
//! +--------+---------+-------+-----------+------------+----------+---------+
//! | Payload (Length bytes, raw bincode or LZ4-compressed bincode)          |
//! +------------------------------------------------------------------------+
//! ```

pub mod codec;
pub mod messages;

pub use codec::{
    FrameFlags, FrameHeader, ProtocolError, WsmCodec, decode_message, encode_message,
    HEADER_SIZE, MAX_FRAME_PAYLOAD, PROTOCOL_MAGIC, PROTOCOL_VERSION,
};
pub use messages::*;
