//! Hex / Base64 / percent-encoding helpers, no dependencies.
//!
//! Decoders that end in `_in_place` reuse the input buffer's allocation:
//! decoded bytes are written over the compacted input and the buffer is
//! truncated. On invalid input the buffer is left containing the compacted
//! (whitespace/colon-stripped) input.

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn nib(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn b64_val(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

// All encoder output is ASCII, so converting the finished byte buffer to
// String skips per-character UTF-8 validation.
fn ascii_string(bytes: Vec<u8>) -> String {
    debug_assert!(bytes.is_ascii());
    unsafe { String::from_utf8_unchecked(bytes) }
}

// ---------- hex ----------

pub fn hex_encode_into(out: &mut Vec<u8>, data: &[u8]) {
    out.reserve(data.len() * 2);
    for &b in data {
        out.push(HEX_LOWER[(b >> 4) as usize]);
        out.push(HEX_LOWER[(b & 15) as usize]);
    }
}

pub fn hex_encode(data: &[u8]) -> String {
    let mut out = Vec::with_capacity(data.len() * 2);
    hex_encode_into(&mut out, data);
    ascii_string(out)
}

/// Decode hex bytes that are already free of whitespace and colons.
fn hex_decode_compacted(buf: &mut Vec<u8>) -> bool {
    let n = buf.len();
    if n % 2 != 0 || buf.iter().any(|&b| nib(b).is_none()) {
        return false;
    }
    for i in 0..n / 2 {
        let hi = nib(buf[i * 2]).unwrap();
        let lo = nib(buf[i * 2 + 1]).unwrap();
        buf[i] = hi * 16 + lo;
    }
    buf.truncate(n / 2);
    true
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let mut buf = Vec::with_capacity(s.len());
    for b in s.bytes() {
        if !b.is_ascii_whitespace() && b != b':' {
            buf.push(b);
        }
    }
    hex_decode_compacted(&mut buf).then_some(buf)
}

/// Decode hex in place, stripping whitespace and colons from `buf`.
pub fn hex_decode_in_place(buf: &mut Vec<u8>) -> bool {
    let mut w = 0;
    for i in 0..buf.len() {
        let b = buf[i];
        if !b.is_ascii_whitespace() && b != b':' {
            buf[w] = b;
            w += 1;
        }
    }
    buf.truncate(w);
    hex_decode_compacted(buf)
}

// ---------- base64 ----------

/// Validate a compacted base64 slice and return its exact decoded length.
/// Accepts padded and unpadded input, plus both standard and URL alphabets.
fn b64_decoded_len(src: &[u8]) -> Option<usize> {
    let n = src.len();
    if n % 4 == 1 {
        return None;
    }
    let full = n / 4;
    let rem = n % 4;
    let mut len = full * 3;
    for i in 0..full {
        let base = i * 4;
        let c0 = src[base];
        let c1 = src[base + 1];
        let c2 = src[base + 2];
        let c3 = src[base + 3];
        if i + 1 == full && rem == 0 {
            if b64_val(c0).is_none() || b64_val(c1).is_none() {
                return None;
            }
            if c2 == b'=' {
                if c3 != b'=' {
                    return None;
                }
                len -= 2;
            } else if c3 == b'=' {
                if b64_val(c2).is_none() {
                    return None;
                }
                len -= 1;
            } else if b64_val(c2).is_none() || b64_val(c3).is_none() {
                return None;
            }
        } else if b64_val(c0).is_none()
            || b64_val(c1).is_none()
            || b64_val(c2).is_none()
            || b64_val(c3).is_none()
        {
            return None;
        }
    }
    if rem != 0 && src[full * 4..].iter().any(|&c| b64_val(c).is_none()) {
        return None;
    }
    Some(len + rem.saturating_sub(1))
}

fn b64_encode_into(out: &mut Vec<u8>, data: &[u8], alphabet: &[u8; 64], pad: bool) {
    let rem = data.len() % 3;
    let cap = (data.len() / 3) * 4
        + if pad {
            if rem == 0 { 0 } else { 4 }
        } else {
            match rem { 0 => 0, 1 => 2, 2 => 3, _ => 0 }
        };
    out.reserve(cap);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (c.get(1).copied().unwrap_or(0) as u32) << 8
            | c.get(2).copied().unwrap_or(0) as u32;
        out.push(alphabet[((n >> 18) & 63) as usize]);
        out.push(alphabet[((n >> 12) & 63) as usize]);
        if c.len() > 1 {
            out.push(alphabet[((n >> 6) & 63) as usize]);
        } else if pad {
            out.push(b'=');
        }
        if c.len() > 2 {
            out.push(alphabet[(n & 63) as usize]);
        } else if pad {
            out.push(b'=');
        }
    }
}

/// Decode compacted base64 bytes into the same buffer, writing at most as
/// many bytes as were consumed. Whitespace must already be stripped.
fn b64_decode_compacted(buf: &mut Vec<u8>) -> bool {
    let expected = match b64_decoded_len(buf) {
        Some(n) => n,
        None => return false,
    };
    let n = buf.len();
    let mut i = 0;
    let mut o = 0;
    while i + 4 <= n {
        let c0 = buf[i];
        let c1 = buf[i + 1];
        let c2 = buf[i + 2];
        let c3 = buf[i + 3];
        let v = (b64_val(c0).unwrap_or(0) as u32) << 18
            | (b64_val(c1).unwrap_or(0) as u32) << 12
            | (b64_val(c2).unwrap_or(0) as u32) << 6
            | b64_val(c3).unwrap_or(0) as u32;
        buf[o] = (v >> 16) as u8;
        o += 1;
        if c2 != b'=' {
            buf[o] = (v >> 8) as u8;
            o += 1;
        }
        if c3 != b'=' {
            buf[o] = v as u8;
            o += 1;
        }
        i += 4;
    }
    if i < n {
        let mut v = 0u32;
        let mut j = i;
        while j < n {
            v |= (b64_val(buf[j]).unwrap() as u32) << (18 - (j - i) * 6);
            j += 1;
        }
        buf[o] = (v >> 16) as u8;
        o += 1;
        if n - i == 3 {
            buf[o] = (v >> 8) as u8;
            o += 1;
        }
    }
    debug_assert_eq!(o, expected);
    buf.truncate(expected);
    true
}

pub fn base64_encode_into(out: &mut Vec<u8>, data: &[u8]) {
    b64_encode_into(out, data, B64, true);
}

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = Vec::with_capacity((data.len() + 2) / 3 * 4);
    base64_encode_into(&mut out, data);
    ascii_string(out)
}

pub fn base64url_encode_into(out: &mut Vec<u8>, data: &[u8]) {
    b64_encode_into(out, data, B64URL, false);
}

pub fn base64url_encode(data: &[u8]) -> String {
    let rem = data.len() % 3;
    let cap = (data.len() / 3) * 4 + match rem { 0 => 0, 1 => 2, 2 => 3, _ => 0 };
    let mut out = Vec::with_capacity(cap);
    base64url_encode_into(&mut out, data);
    ascii_string(out)
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut buf = Vec::with_capacity(s.len());
    buf.extend(s.bytes().filter(|c| !c.is_ascii_whitespace()));
    b64_decode_compacted(&mut buf).then_some(buf)
}

/// Decode base64 in place, stripping whitespace from `buf`. Both padded and
/// unpadded input and both standard/URL alphabets are accepted.
pub fn base64_decode_in_place(buf: &mut Vec<u8>) -> bool {
    let mut w = 0;
    for i in 0..buf.len() {
        let b = buf[i];
        if !b.is_ascii_whitespace() {
            buf[w] = b;
            w += 1;
        }
    }
    buf.truncate(w);
    b64_decode_compacted(buf)
}

// ---------- percent ----------

pub fn percent_encode_bytes(input: &[u8], keep: impl Fn(u8) -> bool) -> String {
    let mut out = Vec::with_capacity(input.len());
    for &c in input {
        if keep(c) {
            out.push(c);
        } else {
            out.push(b'%');
            out.push(HEX_UPPER[(c >> 4) as usize]);
            out.push(HEX_UPPER[(c & 15) as usize]);
        }
    }
    ascii_string(out)
}

pub fn percent_encode(input: &str) -> String {
    percent_encode_bytes(input.as_bytes(), |c| {
        c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~')
    })
}

/// Percent-decode `buf` in place. Invalid `%` sequences are left verbatim.
pub fn percent_decode_in_place(buf: &mut Vec<u8>) {
    let n = buf.len();
    let mut i = 0;
    let mut w = 0;
    while i < n {
        if buf[i] == b'%' && i + 2 < n {
            if let (Some(hi), Some(lo)) = (nib(buf[i + 1]), nib(buf[i + 2])) {
                let b = hi * 16 + lo;
                buf[w] = b;
                w += 1;
                i += 3;
                continue;
            }
        }
        let b = buf[i];
        buf[w] = b;
        w += 1;
        i += 1;
    }
    buf.truncate(w);
}

pub fn percent_decode(input: &str) -> Vec<u8> {
    let mut buf = input.as_bytes().to_vec();
    percent_decode_in_place(&mut buf);
    buf
}

pub fn percent_decode_str(input: &str) -> String {
    let mut buf = input.as_bytes().to_vec();
    percent_decode_in_place(&mut buf);
    match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

// ---------- PEM ----------

fn pem_marker(text: &str, prefix: &str, suffix: &str, label: &str, from: usize) -> Option<usize> {
    let mut pos = from;
    loop {
        let rel = text.get(pos..)?.find(prefix)?;
        let start = pos + rel + prefix.len();
        let rest = text.get(start..)?;
        if rest.starts_with(label) && rest.get(label.len()..)?.starts_with(suffix) {
            return Some(pos + rel);
        }
        pos = start;
    }
}

/// Extract the DER payload of the first PEM block of a given label.
pub fn pem_decode(text: &str, label: &str) -> Option<Vec<u8>> {
    let begin = pem_marker(text, "-----BEGIN ", "-----", label, 0)?;
    let body_start = begin + 11 + label.len() + 5;
    let end = pem_marker(text, "-----END ", "-----", label, body_start)?;
    let mut buf = Vec::with_capacity(end - body_start);
    for b in text[body_start..end].bytes() {
        if !b.is_ascii_whitespace() {
            buf.push(b);
        }
    }
    b64_decode_compacted(&mut buf).then_some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_decode("Zm9v").unwrap(), b"foo");
        assert_eq!(base64_decode("Zg==").unwrap(), b"f");
        assert_eq!(base64_decode("Zm8=").unwrap(), b"fo");
        assert_eq!(hex_decode("0a:FF"), Some(vec![0x0a, 0xff]));
    }

    #[test]
    fn base64_unpadded_url_and_whitespace() {
        let data = b"\xfb\xff\xbf hello\nworld";
        let std = base64_encode(data);
        let url = base64url_encode(data);
        assert!(!url.contains('+') && !url.contains('/') && !url.contains('='));
        assert_eq!(base64_decode(&url).unwrap(), data);
        assert_eq!(base64_decode(&std.replace('=', "")).unwrap(), data);
        let spaced: String = std.chars().flat_map(|c| [c, '\n']).collect();
        assert_eq!(base64_decode(&spaced).unwrap(), data);
        for n in 0..24 {
            let bytes: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(base64_decode(&base64_encode(&bytes)).unwrap(), bytes);
            assert_eq!(base64_decode(&base64url_encode(&bytes)).unwrap(), bytes);
        }
    }

    #[test]
    fn base64_rejects_bad_input() {
        for bad in ["A", "AAAAA", "A===", "AB=C", "====", "Zg=A", "!!!!!"] {
            assert_eq!(base64_decode(bad), None, "input: {bad}");
        }
    }

    #[test]
    fn base64_decode_in_place_reuses_buffer() {
        let mut buf = b" Zm9v\nYmFy ".to_vec();
        let cap = buf.capacity();
        assert!(base64_decode_in_place(&mut buf));
        assert_eq!(buf, b"foobar");
        assert_eq!(buf.capacity(), cap);
        let mut bad = b"Zg=A".to_vec();
        assert!(!base64_decode_in_place(&mut bad));
        assert_eq!(bad, b"Zg=A");
    }

    #[test]
    fn hex_roundtrip_and_in_place() {
        let hex = hex_encode(&[0x00, 0x0a, 0xff, 0x42]);
        assert_eq!(hex, "000aff42");
        assert_eq!(hex_decode(" 00:0a FF\n42").unwrap(), vec![0, 10, 255, 66]);
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode("gg"), None);
        let mut buf = b"00:0a FF\n42".to_vec();
        let cap = buf.capacity();
        assert!(hex_decode_in_place(&mut buf));
        assert_eq!(buf, vec![0, 10, 255, 66]);
        assert_eq!(buf.capacity(), cap);
        let mut bad = b"0".to_vec();
        assert!(!hex_decode_in_place(&mut bad));
        assert_eq!(bad, b"0");
    }

    #[test]
    fn percent_codecs() {
        assert_eq!(percent_encode("a b&c~"), "a%20b%26c~");
        assert_eq!(percent_decode("%41%2f%zz%C3"), b"A/%zz\xc3");
        assert_eq!(percent_decode_str("%D0%BF%D1%80%D0%B8%D0%B2%D0%B5%D1%82"), "привет");
        let mut buf = b"%41%2f%zz".to_vec();
        let cap = buf.capacity();
        percent_decode_in_place(&mut buf);
        assert_eq!(buf, b"A/%zz");
        assert_eq!(buf.capacity(), cap);
    }

    #[test]
    fn pem() {
        let pem = "-----BEGIN DATA-----\nZm9v\nYmFy\n-----END DATA-----";
        assert_eq!(pem_decode(pem, "DATA").unwrap(), b"foobar");
        assert_eq!(pem_decode(pem, "OTHER"), None);
    }
}
