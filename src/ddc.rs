//! DDC/CI framing as spoken by Gigabyte monitors behind a USB-to-I²C bridge.
//!
//! Requests are standard DDC/CI frames (`6E 51 <0x80|len> <opcode> <payload…>`). Over the VIA hub
//! bridge they are sent **without** a checksum, exactly as Gigabyte's own tool does; the monitor
//! accepts them. Replies are standard DDC/CI replies with a valid checksum, preceded on the
//! `2109:8883` bridge by one prefix byte (`0x6F`, the I²C read address).
//!
//! See `docs/PROTOCOL.md` §3 and §8.

use std::fmt;

/// DDC/CI destination address of the display (write side).
pub const DISPLAY_ADDR: u8 = 0x6E;
/// DDC/CI source address of the host.
pub const HOST_ADDR: u8 = 0x51;
/// Virtual host address used as the checksum seed for display→host replies.
pub const HOST_VIRTUAL_ADDR: u8 = 0x50;

pub const OP_GET_VCP: u8 = 0x01;
pub const OP_GET_VCP_REPLY: u8 = 0x02;
pub const OP_SET_VCP: u8 = 0x03;
pub const OP_CAPABILITIES: u8 = 0xF3;
pub const OP_CAPABILITIES_REPLY: u8 = 0xE3;

/// Gigabyte's manufacturer VCP code; the byte after it selects the setting ("sub-command").
pub const GIGABYTE_VCP: u8 = 0xE0;
/// VCP byte in a reply to an `E0 <sub>` get when the firmware handles that sub-command.
/// Unhandled subs echo `E0` with type 0 and stale values instead.
pub const E0_HANDLED: u8 = 0xFE;

/// XOR checksum over `bytes`, seeded with `seed`.
pub fn checksum(seed: u8, bytes: &[u8]) -> u8 {
    bytes.iter().fold(seed, |acc, b| acc ^ b)
}

/// Build a host→display frame (no checksum) from an opcode followed by its payload.
pub fn frame(op_and_payload: &[u8]) -> Vec<u8> {
    assert!(!op_and_payload.is_empty() && op_and_payload.len() <= 0x7F);
    let mut out = Vec::with_capacity(3 + op_and_payload.len());
    out.push(DISPLAY_ADDR);
    out.push(HOST_ADDR);
    out.push(0x80 | op_and_payload.len() as u8);
    out.extend_from_slice(op_and_payload);
    out
}

/// Get a standard VCP code, in the form Gigabyte's tool sends it (`… 83 01 <code> 00`).
pub fn get_vcp(code: u8) -> Vec<u8> {
    frame(&[OP_GET_VCP, code, 0x00])
}

/// Get a Gigabyte `E0 <sub>` setting.
pub fn get_e0(sub: u8) -> Vec<u8> {
    frame(&[OP_GET_VCP, GIGABYTE_VCP, sub])
}

/// Set a standard VCP code to a 16-bit value.
pub fn set_vcp(code: u8, value: u16) -> Vec<u8> {
    let [hi, lo] = value.to_be_bytes();
    frame(&[OP_SET_VCP, code, hi, lo])
}

/// Set a Gigabyte `E0 <sub>` setting to an 8-bit value.
pub fn set_e0(sub: u8, value: u8) -> Vec<u8> {
    frame(&[OP_SET_VCP, GIGABYTE_VCP, sub, value])
}

/// Set a Gigabyte `E0 <sub>` setting with a multi-byte payload (e.g. game timer `E0 26 <min> <sec>`).
pub fn set_e0_bytes(sub: u8, data: &[u8]) -> Vec<u8> {
    let mut p = vec![OP_SET_VCP, GIGABYTE_VCP, sub];
    p.extend_from_slice(data);
    frame(&p)
}

/// Request one chunk of the capabilities string starting at `offset`.
pub fn capabilities(offset: u16) -> Vec<u8> {
    let [hi, lo] = offset.to_be_bytes();
    frame(&[OP_CAPABILITIES, hi, lo])
}

/// A decoded "Get VCP Feature Reply".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VcpReply {
    /// 0 = no error, 1 = unsupported VCP code.
    pub result: u8,
    /// VCP code echoed by the display. For `E0` gets: [`E0_HANDLED`] or `0xE0` (unhandled).
    pub code: u8,
    /// VCP type (0 = set parameter, 1 = momentary). Gigabyte uses 1 for handled `E0` subs.
    pub kind: u8,
    pub max: u16,
    pub current: u16,
}

impl VcpReply {
    /// For an `E0` get: whether the firmware actually handled the sub-command.
    pub fn e0_handled(&self) -> bool {
        self.result == 0 && self.code == E0_HANDLED && self.kind == 1
    }
}

/// A decoded display→host message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Vcp(VcpReply),
    /// DDC/CI null message (`6E 80 BE`): the display is busy or has nothing to say.
    Null,
    Capabilities { offset: u16, data: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    TooShort(usize),
    BadSource(u8),
    BadLength(u8),
    BadChecksum { expected: u8, found: u8 },
    UnexpectedOpcode(u8),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::TooShort(n) => write!(f, "reply too short ({n} bytes)"),
            ParseError::BadSource(b) => write!(f, "unexpected source byte {b:#04x}"),
            ParseError::BadLength(b) => write!(f, "bad length byte {b:#04x}"),
            ParseError::BadChecksum { expected, found } => {
                write!(f, "bad checksum: expected {expected:#04x}, found {found:#04x}")
            }
            ParseError::UnexpectedOpcode(b) => write!(f, "unexpected reply opcode {b:#04x}"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Parse a reply buffer as read from the bridge. `prefix` is the number of bridge bytes before the
/// DDC/CI message (1 for the `2109:8883` VIA bridge, which prepends `0x6F`).
pub fn parse_reply(buf: &[u8], prefix: usize) -> Result<Reply, ParseError> {
    let body = buf.get(prefix..).ok_or(ParseError::TooShort(buf.len()))?;
    if body.len() < 3 {
        return Err(ParseError::TooShort(buf.len()));
    }
    if body[0] != DISPLAY_ADDR {
        return Err(ParseError::BadSource(body[0]));
    }
    if body[1] & 0x80 == 0 {
        return Err(ParseError::BadLength(body[1]));
    }
    let n = (body[1] & 0x7F) as usize;
    if body.len() < 3 + n {
        return Err(ParseError::TooShort(buf.len()));
    }
    let found = body[2 + n];
    let expected = checksum(HOST_VIRTUAL_ADDR, &body[..2 + n]);
    if found != expected {
        return Err(ParseError::BadChecksum { expected, found });
    }
    if n == 0 {
        return Ok(Reply::Null);
    }
    let p = &body[2..2 + n];
    match p[0] {
        OP_GET_VCP_REPLY if n == 8 => Ok(Reply::Vcp(VcpReply {
            result: p[1],
            code: p[2],
            kind: p[3],
            max: u16::from_be_bytes([p[4], p[5]]),
            current: u16::from_be_bytes([p[6], p[7]]),
        })),
        OP_CAPABILITIES_REPLY if n >= 3 => Ok(Reply::Capabilities {
            offset: u16::from_be_bytes([p[1], p[2]]),
            data: p[3..].to_vec(),
        }),
        op => Err(ParseError::UnexpectedOpcode(op)),
    }
}

/// Whether a raw buffer starts with a DDC/CI null message (after the bridge prefix).
pub fn is_null(buf: &[u8], prefix: usize) -> bool {
    matches!(buf.get(prefix..prefix + 3), Some([DISPLAY_ADDR, 0x80, 0xBE]))
}

/// Extract an ASCII string reply (model name `E0 5E`, product id `E0 16`). These replies carry
/// text in the value slots and do not have a usable length/checksum, so they are read as
/// "text from offset 6 of the DDC body up to the first NUL or non-printable byte".
pub fn parse_string_reply(buf: &[u8], prefix: usize) -> Option<String> {
    let body = buf.get(prefix..)?;
    if body.len() < 7 || body[0] != DISPLAY_ADDR || body[2] != OP_GET_VCP_REPLY || body[3] != 0 {
        return None;
    }
    let text: String = body[6..]
        .iter()
        .take_while(|&&b| (0x20..0x7F).contains(&b))
        .map(|&b| b as char)
        .collect();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }

    #[test]
    fn request_frames_match_captured_traffic() {
        assert_eq!(set_vcp(0x10, 90), hex("6E 51 84 03 10 00 5A"));
        assert_eq!(get_vcp(0x10), hex("6E 51 83 01 10 00"));
        assert_eq!(get_e0(0x5E), hex("6E 51 83 01 E0 5E"));
        assert_eq!(set_e0(0x22, 1), hex("6E 51 84 03 E0 22 01"));
        assert_eq!(set_e0(0x69, 1), hex("6E 51 84 03 E0 69 01"));
        assert_eq!(set_e0_bytes(0x26, &[5, 0]), hex("6E 51 85 03 E0 26 05 00"));
        assert_eq!(capabilities(0x100), hex("6E 51 83 F3 01 00"));
    }

    #[test]
    fn parses_standard_vcp_reply() {
        let r = parse_reply(&hex("6F 6E 88 02 00 10 00 00 64 00 5A 9A"), 1).unwrap();
        assert_eq!(
            r,
            Reply::Vcp(VcpReply { result: 0, code: 0x10, kind: 0, max: 100, current: 90 })
        );
    }

    #[test]
    fn parses_handled_e0_reply() {
        let Reply::Vcp(v) = parse_reply(&hex("6F 6E 88 02 00 FE 01 00 FF 00 08 BC"), 1).unwrap()
        else {
            panic!()
        };
        assert!(v.e0_handled());
        assert_eq!((v.max, v.current), (255, 8));
    }

    #[test]
    fn detects_unhandled_e0_reply() {
        // E0 10 on an M27Q: echoes E0 / type 0 with stale values.
        let mut b = hex("6F 6E 88 02 00 E0 00 00 02 00 00 00");
        b[11] = checksum(HOST_VIRTUAL_ADDR, &b[1..11]);
        let Reply::Vcp(v) = parse_reply(&b, 1).unwrap() else { panic!() };
        assert!(!v.e0_handled());
    }

    #[test]
    fn detects_null_message() {
        let b = hex("6F 6E 80 BE 6E 80 BE 6E 80 BE 6E 80");
        assert!(is_null(&b, 1));
        assert_eq!(parse_reply(&b, 1).unwrap(), Reply::Null);
    }

    #[test]
    fn rejects_bad_checksum() {
        let b = hex("6F 6E 88 02 00 10 00 00 64 00 5A 00");
        assert!(matches!(parse_reply(&b, 1), Err(ParseError::BadChecksum { .. })));
    }

    #[test]
    fn parses_capabilities_chunks() {
        let first = hex(
            "6F 6E A3 E3 00 00 28 70 72 6F 74 28 6D 6F 6E 69 74 6F 72 29 74 79 70 65 28 6C 63 64 29 \
             6D 6F 64 65 6C 28 4D 32 37 5F 6E",
        );
        let Reply::Capabilities { offset, data } = parse_reply(&first, 1).unwrap() else { panic!() };
        assert_eq!(offset, 0);
        assert_eq!(std::str::from_utf8(&data).unwrap(), "(prot(monitor)type(lcd)model(M27");

        let last = hex("6F 6E 90 E3 01 00 29 6D 70 75 5F 76 65 72 28 30 31 29 29 1A 6E 90 E3 01");
        let Reply::Capabilities { offset, data } = parse_reply(&last, 1).unwrap() else { panic!() };
        assert_eq!(offset, 0x100);
        assert_eq!(std::str::from_utf8(&data).unwrap(), ")mpu_ver(01))");
    }

    #[test]
    fn parses_model_string() {
        let mut b = hex("6F 6E 88 02 00 FE 01 4D 32 37 51");
        b.resize(32, 0);
        b.extend(hex("52 6E 88 02"));
        assert_eq!(parse_string_reply(&b, 1).as_deref(), Some("M27Q"));
    }
}
