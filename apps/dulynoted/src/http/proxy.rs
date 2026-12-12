//! The PROXY protocol preamble, v1 and v2, as a pure parser.
//!
//! A tunneled connection reaches the loopback socket with the visitor's address prepended
//! (opentunnel sends TCP4/TCP6, or UNKNOWN/LOCAL when it could not read the peer). Before any HTTP
//! byte is read, the header must be consumed and its source address taken as the client, otherwise
//! every visitor looks like 127.0.0.1 and the rate limits are meaningless.
//!
//! The parser never reads past the header and never guesses: `NeedMore` means the buffer could
//! still become a valid header, `Invalid` means it cannot.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The longest v1 line, CRLF included.
pub const V1_MAX: usize = 107;
/// The longest v2 body the specification allows.
pub const V2_MAX_BODY: usize = 4096;
/// The v2 signature that starts every v2 header.
pub const V2_SIGNATURE: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";

const V1_PREFIX: &[u8] = b"PROXY ";
const V2_VERSION: u8 = 0x20;
const V2_COMMAND_PROXY: u8 = 0x01;
const V2_FAMILY_TCP4: u8 = 0x01;
const V2_FAMILY_TCP6: u8 = 0x02;

/// What a header said: the visitor's address (`None` for UNKNOWN/LOCAL) and how many bytes the
/// header took, which is where the HTTP request starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub source: Option<IpAddr>,
    pub consumed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NeedMore,
    Invalid,
}

/// Parse a header from the start of `buf`.
pub fn parse(buf: &[u8]) -> Result<Parsed, Error> {
    if buf.is_empty() {
        return Err(Error::NeedMore);
    }
    if V2_SIGNATURE.starts_with(buf) {
        return Err(Error::NeedMore);
    }
    if buf.starts_with(&V2_SIGNATURE) {
        return parse_v2(buf);
    }
    if V1_PREFIX.starts_with(buf) {
        return Err(Error::NeedMore);
    }
    if !buf.starts_with(V1_PREFIX) {
        return Err(Error::Invalid);
    }
    parse_v1(buf)
}

fn parse_v1(buf: &[u8]) -> Result<Parsed, Error> {
    let Some(end) = find_crlf(buf) else {
        return if buf.len() > V1_MAX {
            Err(Error::Invalid)
        } else {
            Err(Error::NeedMore)
        };
    };
    let consumed = end + 2;
    if consumed > V1_MAX {
        return Err(Error::Invalid);
    }
    let line = std::str::from_utf8(&buf[..end]).map_err(|_| Error::Invalid)?;
    let mut fields = line.split(' ');
    if fields.next() != Some("PROXY") {
        return Err(Error::Invalid);
    }
    let Some(family) = fields.next() else {
        return Err(Error::Invalid);
    };
    let source = match family {
        // Anything after UNKNOWN is unspecified; the specification says to ignore it.
        "UNKNOWN" => None,
        "TCP4" | "TCP6" => {
            let source: IpAddr = fields
                .next()
                .ok_or(Error::Invalid)?
                .parse()
                .map_err(|_| Error::Invalid)?;
            let destination: IpAddr = fields
                .next()
                .ok_or(Error::Invalid)?
                .parse()
                .map_err(|_| Error::Invalid)?;
            // The ports are validated but not used: the visitor's address is what the
            // service needs, and the port is part of the header's shape.
            let _source_port: u16 = fields
                .next()
                .ok_or(Error::Invalid)?
                .parse()
                .map_err(|_| Error::Invalid)?;
            let _destination_port: u16 = fields
                .next()
                .ok_or(Error::Invalid)?
                .parse()
                .map_err(|_| Error::Invalid)?;
            if fields.next().is_some() {
                return Err(Error::Invalid);
            }
            let want_v6 = family == "TCP6";
            if source.is_ipv6() != want_v6 || destination.is_ipv6() != want_v6 {
                return Err(Error::Invalid);
            }
            Some(source)
        }
        _ => return Err(Error::Invalid),
    };
    Ok(Parsed { source, consumed })
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|window| window == b"\r\n")
}

fn parse_v2(buf: &[u8]) -> Result<Parsed, Error> {
    if buf.len() < 16 {
        return Err(Error::NeedMore);
    }
    let command = buf[12];
    let family = buf[13];
    let length = usize::from(u16::from_be_bytes([buf[14], buf[15]]));
    if length > V2_MAX_BODY {
        return Err(Error::Invalid);
    }
    let total = 16 + length;
    if buf.len() < total {
        return Err(Error::NeedMore);
    }
    if command & 0xf0 != V2_VERSION {
        return Err(Error::Invalid);
    }
    let body = &buf[16..total];
    let source = match command & 0x0f {
        // LOCAL: the connection is the proxy's own, so there is no visitor to name.
        0x00 => None,
        V2_COMMAND_PROXY => match family >> 4 {
            V2_FAMILY_TCP4 => {
                if body.len() < 12 {
                    return Err(Error::Invalid);
                }
                Some(IpAddr::V4(Ipv4Addr::new(
                    body[0], body[1], body[2], body[3],
                )))
            }
            V2_FAMILY_TCP6 => {
                if body.len() < 36 {
                    return Err(Error::Invalid);
                }
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&body[..16]);
                Some(IpAddr::V6(Ipv6Addr::from(octets)))
            }
            // AF_UNSPEC and AF_UNIX name no IP address.
            _ => None,
        },
        _ => return Err(Error::Invalid),
    };
    // TLVs, when present, sit inside the announced length and are never inspected.
    Ok(Parsed {
        source,
        consumed: total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v1_line(family: &str, source: &str) -> Vec<u8> {
        format!("PROXY {family} {source} 0.0.0.0 12345 443\r\n").into_bytes()
    }

    #[test]
    fn parses_a_v1_tcp4_header() {
        let line = v1_line("TCP4", "198.51.100.7");
        let parsed = parse(&line).expect("header");
        assert_eq!(parsed.source, Some("198.51.100.7".parse().expect("addr")));
        assert_eq!(parsed.consumed, line.len());
    }

    #[test]
    fn parses_unknown_and_rejects_bad_families() {
        assert_eq!(
            parse(b"PROXY UNKNOWN\r\n"),
            Ok(Parsed {
                source: None,
                consumed: 15
            })
        );
        assert_eq!(
            parse(b"PROXY UDP4 1.2.3.4 5.6.7.8 1 2\r\n"),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse(b"PROXY TCP4 1.2.3.4 5.6.7.8 1\r\n"),
            Err(Error::Invalid)
        );
    }

    #[test]
    fn needs_more_until_the_line_is_complete() {
        assert_eq!(parse(b"PRO"), Err(Error::NeedMore));
        assert_eq!(parse(b"PROXY TCP4 1.2.3.4"), Err(Error::NeedMore));
        assert_eq!(parse(b"P"), Err(Error::NeedMore));
        assert_eq!(parse(b"GET / HTTP/1.1\r\n"), Err(Error::Invalid));
    }

    #[test]
    fn v1_line_over_the_limit_is_invalid() {
        let long = format!("PROXY UNKNOWN{}\r\n", " ".repeat(V1_MAX));
        assert_eq!(parse(long.as_bytes()), Err(Error::Invalid));
    }

    #[test]
    fn v2_tcp4_with_a_tlv_skips_the_tlv() {
        let mut header = Vec::new();
        header.extend_from_slice(&V2_SIGNATURE);
        header.push(0x21);
        header.push(0x11);
        let mut body = Vec::new();
        body.extend_from_slice(&[198, 51, 100, 7]);
        body.extend_from_slice(&[0, 0, 0, 0]);
        body.extend_from_slice(&12345u16.to_be_bytes());
        body.extend_from_slice(&443u16.to_be_bytes());
        body.extend_from_slice(&[0x02, 0x00, 0x03, b'a', b'b', b'c']);
        header.extend_from_slice(&(body.len() as u16).to_be_bytes());
        header.extend_from_slice(&body);
        let parsed = parse(&header).expect("header");
        assert_eq!(parsed.source, Some("198.51.100.7".parse().expect("addr")));
        assert_eq!(parsed.consumed, header.len());
    }

    #[test]
    fn v2_local_has_no_source() {
        let mut header = Vec::new();
        header.extend_from_slice(&V2_SIGNATURE);
        header.push(0x20);
        header.push(0x00);
        header.extend_from_slice(&0u16.to_be_bytes());
        assert_eq!(
            parse(&header),
            Ok(Parsed {
                source: None,
                consumed: 16
            })
        );
    }
}
