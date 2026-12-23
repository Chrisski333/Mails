//! A small ASN.1 reader and DER writer for the S/MIME code (CMS messages,
//! certificates, PKCS #12 files, OCSP answers and revocation lists).
//!
//! Why an own reader? Signatures cover the exact bytes that were signed.
//! This reader keeps the position of every element in the original buffer,
//! so `raw()` returns those bytes unchanged instead of an encoding made
//! again (which may differ for BER input). It reads BER as well (indefinite
//! lengths, constructed strings), which Outlook and other programs use for
//! large messages.
//!
//! Reading: `decode(&buf)` → `Node` (class, tag, position, children).
//! Writing: `seq(..)`, `set(..)`, `oid("1.2.3")`, `int(..)`, `octets(..)`,
//! ... each returns the DER encoding as bytes.

use crate::error::{ApiError, ApiResult};

pub const UNIVERSAL: u8 = 0;
pub const CONTEXT: u8 = 2;

/// Universal tags used here.
pub mod t {
    pub const BOOLEAN: u32 = 1;
    pub const INTEGER: u32 = 2;
    pub const BIT_STRING: u32 = 3;
    pub const OCTET_STRING: u32 = 4;
    pub const NULL: u32 = 5;
    pub const OID: u32 = 6;
    pub const ENUMERATED: u32 = 10;
    pub const UTF8: u32 = 12;
    pub const SEQUENCE: u32 = 16;
    pub const SET: u32 = 17;
    pub const PRINTABLE: u32 = 19;
    pub const IA5: u32 = 22;
    pub const UTC_TIME: u32 = 23;
    pub const GENERALIZED_TIME: u32 = 24;
}

/// One element of a decoded buffer.
#[derive(Clone, Debug)]
pub struct Node<'a> {
    pub buf: &'a [u8],
    /// 0 universal, 1 application, 2 context-specific, 3 private
    pub cls: u8,
    pub tag: u32,
    pub constructed: bool,
    pub start: usize,
    pub header: usize,
    pub end: usize,
    /// Content end (without an end-of-contents marker).
    content_end: usize,
    pub children: Vec<Node<'a>>,
}

fn bad(what: &str) -> ApiError {
    ApiError::new(format!("ASN.1: {what}"), "BAD_DATA")
}

/// Decode the element at the start of `buf`.
pub fn decode(buf: &[u8]) -> ApiResult<Node<'_>> {
    decode_at(buf, 0, 0)
}

/// Decode the element at `pos` (BER or DER).
pub fn decode_at(buf: &[u8], mut pos: usize, depth: usize) -> ApiResult<Node<'_>> {
    if depth > 64 {
        return Err(bad("nesting too deep"));
    }
    let start = pos;
    if pos + 2 > buf.len() {
        return Err(bad("element cut off"));
    }
    let first = buf[pos];
    pos += 1;
    let cls = first >> 6;
    let constructed = first & 0x20 != 0;
    let mut tag = (first & 0x1f) as u32;
    if tag == 0x1f {
        // High tag numbers in base-128.
        tag = 0;
        loop {
            let b = *buf.get(pos).ok_or_else(|| bad("tag cut off"))?;
            pos += 1;
            tag = tag.checked_mul(128).ok_or_else(|| bad("tag too large"))? + (b & 0x7f) as u32;
            if b & 0x80 == 0 {
                break;
            }
        }
    }
    let mut len = *buf.get(pos).ok_or_else(|| bad("length missing"))? as usize;
    pos += 1;
    let indefinite = len == 0x80;
    if !indefinite && len & 0x80 != 0 {
        let n = len & 0x7f;
        if n > 4 || pos + n > buf.len() {
            return Err(bad("length too large"));
        }
        len = 0;
        for _ in 0..n {
            len = len * 256 + buf[pos] as usize;
            pos += 1;
        }
    }
    let header = pos - start;
    let mut node = Node { buf, cls, tag, constructed, start, header, end: 0, content_end: 0, children: Vec::new() };
    if indefinite {
        // BER: children until the end-of-contents marker 00 00.
        if !constructed {
            return Err(bad("indefinite primitive"));
        }
        loop {
            if pos + 2 > buf.len() {
                return Err(bad("end-of-contents missing"));
            }
            if buf[pos] == 0 && buf[pos + 1] == 0 {
                node.content_end = pos;
                pos += 2;
                break;
            }
            let child = decode_at(buf, pos, depth + 1)?;
            pos = child.end;
            node.children.push(child);
        }
        node.end = pos;
        return Ok(node);
    }
    let end = pos.checked_add(len).filter(|e| *e <= buf.len()).ok_or_else(|| bad("element longer than the data"))?;
    node.end = end;
    node.content_end = end;
    if constructed {
        while pos < end {
            let child = decode_at(buf, pos, depth + 1)?;
            pos = child.end;
            node.children.push(child);
        }
    }
    Ok(node)
}

impl<'a> Node<'a> {
    /// The original bytes of the element (header included).
    pub fn raw(&self) -> &'a [u8] {
        &self.buf[self.start..self.end]
    }
    /// The content bytes as stored (for primitive elements: the value).
    pub fn value(&self) -> &'a [u8] {
        &self.buf[self.start + self.header..self.content_end]
    }
    /// A universal element with this tag?
    pub fn is(&self, tag: u32) -> bool {
        self.cls == UNIVERSAL && self.tag == tag
    }
    /// The context-specific element [n]?
    pub fn is_ctx(&self, n: u32) -> bool {
        self.cls == CONTEXT && self.tag == n
    }
    pub fn kid(&self, i: usize) -> Option<&Node<'a>> {
        self.children.get(i)
    }
    /// Content bytes of a string-like element; constructed (BER) strings are joined.
    pub fn bytes(&self) -> Vec<u8> {
        if !self.constructed {
            return self.value().to_vec();
        }
        self.children.iter().flat_map(|c| c.bytes()).collect()
    }
    /// Dotted text of an OBJECT IDENTIFIER.
    pub fn oid(&self) -> String {
        if self.constructed {
            return String::new();
        }
        let v = self.value();
        let mut parts: Vec<u64> = Vec::new();
        let mut n: u64 = 0;
        for &b in v {
            n = n.saturating_mul(128) + (b & 0x7f) as u64;
            if b & 0x80 == 0 {
                if parts.is_empty() {
                    let a = if n < 40 { 0 } else if n < 80 { 1 } else { 2 };
                    parts.push(a);
                    parts.push(n - a * 40);
                } else {
                    parts.push(n);
                }
                n = 0;
            }
        }
        parts.iter().map(u64::to_string).collect::<Vec<_>>().join(".")
    }
    /// INTEGER as upper-case hex without leading zeros (serial numbers).
    pub fn int_hex(&self) -> String {
        let hex: String = self.value().iter().map(|b| format!("{b:02X}")).collect();
        let t = hex.trim_start_matches("00");
        if t.is_empty() { "0".into() } else { t.to_string() }
    }
    /// INTEGER / ENUMERATED as a number (small values).
    pub fn int(&self) -> u64 {
        self.value().iter().fold(0u64, |n, b| n.wrapping_mul(256) + *b as u64)
    }
    /// The content of a positive INTEGER without a leading zero byte.
    pub fn uint_bytes(&self) -> &'a [u8] {
        let v = self.value();
        let i = v.iter().take_while(|b| **b == 0).count().min(v.len().saturating_sub(1));
        &v[i..]
    }
    /// Milliseconds since 1970 of a UTCTime / GeneralizedTime.
    pub fn time(&self) -> Option<i64> {
        let s = std::str::from_utf8(self.value()).ok()?;
        let s = s.strip_suffix('Z')?;
        let (y, rest) = if self.tag == t::UTC_TIME {
            let y: i32 = s.get(0..2)?.parse().ok()?;
            (if y < 50 { 2000 + y } else { 1900 + y }, s.get(2..)?)
        } else {
            (s.get(0..4)?.parse().ok()?, s.get(4..)?)
        };
        let rest = rest.split('.').next()?;
        let num = |i: usize| -> Option<u32> { rest.get(i..i + 2)?.parse().ok() };
        let sec = if rest.len() >= 10 { num(8)? } else { 0 };
        let d = chrono::NaiveDate::from_ymd_opt(y, num(0)?, num(2)?)?.and_hms_opt(num(4)?, num(6)?, sec)?;
        Some(d.and_utc().timestamp_millis())
    }
    /// Content of a BIT STRING without the "unused bits" byte.
    pub fn bit_string(&self) -> Vec<u8> {
        let b = self.bytes();
        if b.is_empty() { b } else { b[1..].to_vec() }
    }
    /// Algorithm OID of an AlgorithmIdentifier.
    pub fn alg(&self) -> String {
        self.kid(0).map(Node::oid).unwrap_or_default()
    }
    /// Text of a string element (UTF8, Printable, IA5, BMP, Teletex).
    pub fn text(&self) -> String {
        let b = self.bytes();
        match self.tag {
            30 => {
                // BMPString: UTF-16BE.
                let u: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&u)
            }
            20 => b.iter().map(|&c| c as char).collect(), // Teletex: Latin-1 in practice
            _ => String::from_utf8_lossy(&b).into_owned(),
        }
    }
}

/* ------------------------------------------------------------------ */
/* Writing (DER)                                                       */
/* ------------------------------------------------------------------ */

fn length_bytes(n: usize) -> Vec<u8> {
    if n < 0x80 {
        return vec![n as u8];
    }
    let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
    let mut out = vec![0x80 | bytes.len() as u8];
    out.extend(bytes);
    out
}

/// An element with an identifier byte and content.
pub fn tlv(first: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    out.extend(length_bytes(content.len()));
    out.extend_from_slice(content);
    out
}

pub fn seq(items: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &items.concat())
}
/// SET OF in DER order (elements sorted by their encoding).
pub fn set(items: &[&[u8]]) -> Vec<u8> {
    let mut v: Vec<&[u8]> = items.to_vec();
    v.sort();
    tlv(0x31, &v.concat())
}
pub fn octets(b: &[u8]) -> Vec<u8> {
    tlv(0x04, b)
}
pub fn null() -> Vec<u8> {
    vec![0x05, 0x00]
}
pub fn bits(b: &[u8]) -> Vec<u8> {
    let mut c = vec![0u8];
    c.extend_from_slice(b);
    tlv(0x03, &c)
}
pub fn utf8(s: &str) -> Vec<u8> {
    tlv(0x0c, s.as_bytes())
}
pub fn ia5(s: &str) -> Vec<u8> {
    tlv(0x16, s.as_bytes())
}
pub fn boolean(v: bool) -> Vec<u8> {
    tlv(0x01, &[if v { 0xff } else { 0 }])
}
/// [n] EXPLICIT (constructed, wraps whole elements).
pub fn explicit(n: u8, items: &[&[u8]]) -> Vec<u8> {
    tlv(0xa0 | n, &items.concat())
}
/// [n] IMPLICIT constructed (replaces the SEQUENCE / SET tag).
pub fn implicit_cons(n: u8, content: &[u8]) -> Vec<u8> {
    tlv(0xa0 | n, content)
}
/// [n] IMPLICIT primitive (replaces e.g. the OCTET STRING tag).
pub fn implicit_prim(n: u8, content: &[u8]) -> Vec<u8> {
    tlv(0x80 | n, content)
}
/// OBJECT IDENTIFIER of dotted text.
pub fn oid(text: &str) -> Vec<u8> {
    let p: Vec<u64> = text.split('.').filter_map(|s| s.parse().ok()).collect();
    if p.len() < 2 {
        return tlv(0x06, &[]);
    }
    let mut out = Vec::new();
    for (i, n) in std::iter::once(40 * p[0] + p[1]).chain(p[2..].iter().copied()).enumerate() {
        let _ = i;
        let mut b = vec![(n & 0x7f) as u8];
        let mut v = n >> 7;
        while v > 0 {
            b.insert(0, (v & 0x7f) as u8 | 0x80);
            v >>= 7;
        }
        out.extend(b);
    }
    tlv(0x06, &out)
}
/// INTEGER of big-endian bytes (made positive, minimal).
pub fn int_bytes(value: &[u8]) -> Vec<u8> {
    let mut b: &[u8] = value;
    while b.len() > 1 && b[0] == 0 && b[1] & 0x80 == 0 {
        b = &b[1..];
    }
    let mut c = Vec::with_capacity(b.len() + 1);
    if b.is_empty() || b[0] & 0x80 != 0 {
        c.push(0);
    }
    c.extend_from_slice(b);
    tlv(0x02, &c)
}
/// INTEGER of a small number.
pub fn int(n: u64) -> Vec<u8> {
    int_bytes(&n.to_be_bytes())
}
/// UTCTime (1950-2049) or GeneralizedTime of milliseconds since 1970.
pub fn time(ms: i64) -> Vec<u8> {
    let d = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    use chrono::Datelike;
    let body = d.format("%m%d%H%M%SZ").to_string();
    let y = d.year();
    if (1950..2050).contains(&y) {
        tlv(0x17, format!("{:02}{body}", y % 100).as_bytes())
    } else {
        tlv(0x18, format!("{y:04}{body}").as_bytes())
    }
}
/// AlgorithmIdentifier: OID with optional parameters.
pub fn alg(id: &str, params: Option<&[u8]>) -> Vec<u8> {
    let o = oid(id);
    match params {
        Some(p) => seq(&[&o, p]),
        None => seq(&[&o]),
    }
}
/// Change the identifier byte of a DER element (e.g. [0] IMPLICIT → SET).
pub fn retag(der: &[u8], first: u8) -> Vec<u8> {
    let mut out = der.to_vec();
    if !out.is_empty() {
        out[0] = first;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let der = seq(&[&oid("1.2.840.113549.1.7.2"), &int(65537), &octets(b"abc"), &time(1_700_000_000_000), &explicit(0, &[&int(0)])]);
        let n = decode(&der).unwrap();
        assert_eq!(n.children.len(), 5);
        assert_eq!(n.kid(0).unwrap().oid(), "1.2.840.113549.1.7.2");
        assert_eq!(n.kid(1).unwrap().int(), 65537);
        assert_eq!(n.kid(2).unwrap().bytes(), b"abc");
        assert_eq!(n.kid(3).unwrap().time(), Some(1_700_000_000_000));
        assert!(n.kid(4).unwrap().is_ctx(0));
        assert_eq!(n.raw(), &der[..]);
        // BER: indefinite length and a constructed OCTET STRING.
        let ber = [0x30, 0x80, 0x24, 0x80, 0x04, 0x01, b'a', 0x04, 0x01, b'b', 0, 0, 0, 0];
        let n = decode(&ber).unwrap();
        assert_eq!(n.kid(0).unwrap().bytes(), b"ab");
        assert_eq!(n.end, ber.len());
        assert_eq!(int_bytes(&[0x80]), vec![0x02, 0x02, 0x00, 0x80]);
    }
}
