//! Minimal, panic-free DER reader (ASN.1) sufficient for X.509 and PKCS#1/8.
//!
//! All input is untrusted: bounds and arithmetic are checked, lengths must use
//! the shortest DER form, and errors are fixed strings that never contain
//! bytes taken from the input.

/// One parsed TLV. `raw` includes the identifier, length and value octets.
#[derive(Debug, Clone, Copy)]
pub struct Tlv<'a> {
    /// First identifier octet (class, constructed bit, low tag number).
    pub tag: u8,
    /// Decoded tag number, including the high-tag-number form.
    pub tag_number: u32,
    pub val: &'a [u8],
    pub raw: &'a [u8],
}

/// A fixed, input-independent description of a parse failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerError(pub &'static str);

impl DerError {
    pub fn message(&self) -> &'static str { self.0 }
}

impl std::fmt::Display for DerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "DER: {}", self.0) }
}

impl std::error::Error for DerError {}

/// Parse one TLV from the front of `data`, returning it and the unparsed tail.
///
/// Accepts ANY tag, short and long definite lengths, and high-tag-number
/// identifiers. Indefinite lengths, non-minimal encodings and overflows are
/// rejected.
pub fn read(data: &[u8]) -> Result<(Tlv<'_>, &[u8]), DerError> {
    let tag = *data.first().ok_or(DerError("short TLV"))?;
    if tag == 0x00 { return Err(DerError("reserved tag")); }

    let mut pos = 1usize;
    let tag_number = if tag & 0x1f == 0x1f {
        let mut n: u32 = 0;
        let mut first_octet = true;
        loop {
            let b = *data.get(pos).ok_or(DerError("truncated tag"))?;
            pos += 1;
            if first_octet && b & 0x7f == 0 { return Err(DerError("non-minimal tag")); }
            first_octet = false;
            n = n.checked_mul(128)
                .and_then(|v| v.checked_add((b & 0x7f) as u32))
                .ok_or(DerError("tag overflow"))?;
            if b & 0x80 == 0 { break; }
        }
        if n < 31 { return Err(DerError("non-minimal tag")); }
        n
    } else {
        (tag & 0x1f) as u32
    };

    let lb = *data.get(pos).ok_or(DerError("short TLV"))?;
    pos += 1;
    let len = if lb & 0x80 == 0 {
        lb as usize
    } else {
        let count = (lb & 0x7f) as usize;
        if count == 0 { return Err(DerError("indefinite length")); }
        if count > size_of::<usize>() { return Err(DerError("length overflow")); }
        let end = pos.checked_add(count).ok_or(DerError("length overflow"))?;
        let octets = data.get(pos..end).ok_or(DerError("truncated length"))?;
        if octets[0] == 0 { return Err(DerError("non-minimal length")); }
        let mut n = 0usize;
        for &b in octets {
            n = n.checked_mul(256)
                .and_then(|v| v.checked_add(b as usize))
                .ok_or(DerError("length overflow"))?;
        }
        if n < 128 { return Err(DerError("non-minimal length")); }
        pos = end;
        n
    };

    let value_end = pos.checked_add(len).ok_or(DerError("length overflow"))?;
    let val = data.get(pos..value_end).ok_or(DerError("truncated value"))?;
    let raw = &data[..value_end]; // value_end <= data.len(): get() above succeeded
    Ok((Tlv { tag, tag_number, val, raw }, &data[value_end..]))
}

/// Alias for [`read`], for callers that explicitly want ASN.1 `ANY`.
pub fn any(data: &[u8]) -> Result<(Tlv<'_>, &[u8]), DerError> { read(data) }

/// Parse one TLV and require the whole input to be that TLV.
pub fn one(data: &[u8]) -> Result<Tlv<'_>, DerError> {
    let (t, rest) = read(data)?;
    if !rest.is_empty() { return Err(DerError("trailing bytes")); }
    Ok(t)
}

/// Parse a sequence of TLVs that must consume the whole input.
pub fn children(mut data: &[u8]) -> Result<Vec<Tlv<'_>>, DerError> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let (t, rest) = read(data)?;
        out.push(t);
        data = rest;
    }
    Ok(out)
}

/// Require an exact identifier octet.
pub fn expect(t: Tlv<'_>, tag: u8) -> Result<Tlv<'_>, DerError> {
    if t.tag != tag { return Err(DerError("unexpected tag")); }
    Ok(t)
}

/// Parse one TLV with a required identifier octet.
pub fn tagged(data: &[u8], tag: u8) -> Result<(Tlv<'_>, &[u8]), DerError> {
    let (t, rest) = read(data)?;
    Ok((expect(t, tag)?, rest))
}

/// Parse a SEQUENCE (tag 0x30) occupying the whole input.
pub fn sequence(data: &[u8]) -> Result<Tlv<'_>, DerError> { expect(one(data)?, 0x30) }

/// Parse the elements of a SEQUENCE OF.
pub fn sequence_elements(t: Tlv<'_>) -> Result<Vec<Tlv<'_>>, DerError> {
    children(expect(t, 0x30)?.val)
}

/// Parse a SET (tag 0x31) occupying the whole input.
pub fn set(data: &[u8]) -> Result<Tlv<'_>, DerError> { expect(one(data)?, 0x31) }

/// Parse a SET OF, checking DER's lexicographic ordering of encodings.
/// Use [`children`] for a plain SET whose components are ordered by tag.
pub fn set_elements(t: Tlv<'_>) -> Result<Vec<Tlv<'_>>, DerError> {
    let items = children(expect(t, 0x31)?.val)?;
    for pair in items.windows(2) {
        if pair[0].raw > pair[1].raw { return Err(DerError("SET OF not sorted")); }
    }
    Ok(items)
}

/// INTEGER: non-empty and minimally encoded.
pub fn integer(t: Tlv<'_>) -> Result<Vec<u8>, DerError> {
    let t = expect(t, 0x02)?;
    let v = t.val;
    if v.is_empty() { return Err(DerError("empty INTEGER")); }
    if v.len() > 1
        && ((v[0] == 0x00 && v[1] & 0x80 == 0) || (v[0] == 0xff && v[1] & 0x80 != 0))
    {
        return Err(DerError("non-minimal INTEGER"));
    }
    Ok(v.to_vec())
}

/// BIT STRING: unused-bit count in range and padding bits zero.
pub fn bit_string(t: Tlv<'_>) -> Result<&[u8], DerError> {
    let t = expect(t, 0x03)?;
    let v = t.val;
    let unused = *v.first().ok_or(DerError("empty BIT STRING"))?;
    if unused > 7 { return Err(DerError("bad unused bits")); }
    if unused > 0 {
        let last = *v.last().ok_or(DerError("empty BIT STRING"))?;
        if v.len() < 2 || last & ((1u8 << unused) - 1) != 0 {
            return Err(DerError("non-zero padding"));
        }
    }
    Ok(&v[1..])
}

/// OCTET STRING (primitive form only).
pub fn octet_string(t: Tlv<'_>) -> Result<&[u8], DerError> { Ok(expect(t, 0x04)?.val) }

/// NULL: tag 0x05 with no content.
pub fn null(t: Tlv<'_>) -> Result<(), DerError> {
    let t = expect(t, 0x05)?;
    if !t.val.is_empty() { return Err(DerError("NULL with content")); }
    Ok(())
}

/// BOOLEAN: DER permits exactly 0x00 and 0xff.
pub fn boolean(t: Tlv<'_>) -> Result<bool, DerError> {
    let t = expect(t, 0x01)?;
    match t.val {
        [0x00] => Ok(false),
        [0xff] => Ok(true),
        _ => Err(DerError("bad BOOLEAN")),
    }
}

const MAX_OID_ARCS: usize = 128;

/// Decode an OBJECT IDENTIFIER into dotted-decimal form.
///
/// Rejects empty or unterminated arcs, non-minimal base-128 encodings, arcs
/// that overflow `u64`, and implausibly long OIDs.
pub fn oid(t: Tlv<'_>) -> Result<String, DerError> {
    let t = expect(t, 0x06)?;
    let bytes = t.val;
    if bytes.is_empty() { return Err(DerError("empty OID")); }
    if bytes[bytes.len() - 1] & 0x80 != 0 { return Err(DerError("truncated OID")); }

    let mut arcs: Vec<u64> = Vec::with_capacity(8);
    let mut value = 0u64;
    let mut fresh = true;
    for &b in bytes {
        if fresh && b == 0x80 { return Err(DerError("non-minimal OID arc")); }
        fresh = false;
        value = value.checked_mul(128)
            .and_then(|v| v.checked_add((b & 0x7f) as u64))
            .ok_or(DerError("OID arc overflow"))?;
        if b & 0x80 == 0 {
            if arcs.len() == MAX_OID_ARCS { return Err(DerError("too many OID arcs")); }
            arcs.push(value);
            value = 0;
            fresh = true;
        }
    }

    // The first subidentifier packs the first two arcs as 40 * a0 + a1.
    let first = arcs[0];
    let (a0, a1) = if first < 40 {
        (0u64, first)
    } else if first < 80 {
        (1u64, first - 40)
    } else {
        (2u64, first - 80)
    };

    let mut out = String::with_capacity(16 + arcs.len() * 4);
    out.push_str(&a0.to_string());
    out.push('.');
    out.push_str(&a1.to_string());
    for arc in &arcs[1..] {
        out.push('.');
        out.push_str(&arc.to_string());
    }
    Ok(out)
}

/// Seconds since 1970 (UTC), ignoring the rare leap second.
///
/// DER requires `YYMMDDHHMMSSZ` for UTCTime and `YYYYMMDDHHMMSSZ` for
/// GeneralizedTime; fractional seconds, offsets and malformed dates are
/// rejected.
pub fn time(t: Tlv<'_>) -> Result<i64, DerError> {
    let (y, mo, d, h, mi, sec) = match t.tag {
        0x17 => {
            let b = t.val;
            if b.len() != 13 || b[12] != b'Z' || !b[..12].iter().all(u8::is_ascii_digit) {
                return Err(DerError("bad UTCTime"));
            }
            let yy = decimal(&b[..2])?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            (year as i32, decimal(&b[2..4])?, decimal(&b[4..6])?,
             decimal(&b[6..8])?, decimal(&b[8..10])?, decimal(&b[10..12])?)
        }
        0x18 => {
            let b = t.val;
            if b.len() != 15 || b[14] != b'Z' || !b[..14].iter().all(u8::is_ascii_digit) {
                return Err(DerError("bad GeneralizedTime"));
            }
            (decimal(&b[..4])? as i32, decimal(&b[4..6])?, decimal(&b[6..8])?,
             decimal(&b[8..10])?, decimal(&b[10..12])?, decimal(&b[12..14])?)
        }
        _ => return Err(DerError("bad time tag")),
    };
    if !(1..=12).contains(&mo) { return Err(DerError("bad month")); }
    if d < 1 || d > days_in_month(y, mo) { return Err(DerError("bad day")); }
    if h > 23 || mi > 59 || sec > 60 { return Err(DerError("bad time")); }
    Ok(days_from_civil(y, mo, d) * 86400 + h as i64 * 3600 + mi as i64 * 60 + sec as i64)
}

fn decimal(bytes: &[u8]) -> Result<u32, DerError> {
    let mut v = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() { return Err(DerError("bad time")); }
        v = v.checked_mul(10)
            .and_then(|n| n.checked_add((b - b'0') as u32))
            .ok_or(DerError("bad time"))?;
    }
    Ok(v)
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) { 29 } else { 28 },
        _ => 0,
    }
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m as i32 + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d as i32 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era as i64 * 146097 + doe as i64 - 719468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;

    fn h(s: &str) -> Vec<u8> { hex_decode(s).expect("test vector must be valid hex") }

    fn wrap(tag: u8, val: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if val.len() < 128 {
            out.push(val.len() as u8);
        } else if val.len() < 256 {
            out.extend_from_slice(&[0x81, val.len() as u8]);
        } else {
            out.extend_from_slice(&[0x82, (val.len() >> 8) as u8, val.len() as u8]);
        }
        out.extend_from_slice(val);
        out
    }

    #[test]
    fn short_and_long_lengths() {
        let data = h("0403616263");
        let t = one(&data).unwrap();
        assert_eq!(t.tag, 0x04);
        assert_eq!(t.val, b"abc");
        assert_eq!(t.raw.len(), 5);

        for &len in &[128usize, 200, 256, 1024] {
            let data = wrap(0x04, &vec![0x41; len]);
            let t = one(&data).unwrap();
            assert_eq!(t.val.len(), len);
            assert!(t.val.iter().all(|&b| b == 0x41));
            assert_eq!(t.raw.len(), data.len());
        }
    }

    #[test]
    fn bad_lengths_and_tags_are_errors() {
        assert!(read(&[]).is_err());
        assert!(read(&[0x04]).is_err());
        assert!(read(&[0x00, 0x00]).is_err());
        assert!(read(&[0x04, 0x80, 0x00]).is_err());             // indefinite
        assert!(read(&[0x04, 0x81, 0x01, 0x41]).is_err());       // long form for 1
        assert!(read(&[0x04, 0x82, 0x00, 0x80]).is_err());       // leading zero
        assert!(read(&[0x04, 0x81]).is_err());                   // truncated length
        assert!(read(&[0x04, 0x82, 0x01]).is_err());             // truncated length
        assert!(read(&[0x04, 0x81, 0x08, 0x41]).is_err());       // truncated value
        assert!(read(&[0x04, 0x89, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
        assert!(read(&[0x04, 0x88, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_err());
        assert!(one(&h("040141ff")).is_err());                   // trailing bytes
        assert_eq!(children(&h("020101020102")).unwrap().len(), 2);
        assert!(children(&h("02010102")).is_err());
    }

    #[test]
    fn high_tag_numbers() {
        let data = h("1f2003414243");
        let (t, rest) = any(&data).unwrap();
        assert_eq!(t.tag, 0x1f);
        assert_eq!(t.tag_number, 32);
        assert_eq!(t.val, b"ABC");
        assert!(rest.is_empty());
        assert!(read(&h("1f1e03414243")).is_err());              // fits in low form
        assert!(read(&[0x1f, 0x80, 0x01, 0x00]).is_err());        // leading zero
        assert!(read(&[0x1f, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]).is_err());
    }

    #[test]
    fn integer_and_bit_string_are_canonical() {
        assert_eq!(integer(one(&h("02020080")).unwrap()).unwrap(), vec![0, 0x80]);
        assert_eq!(integer(one(&h("0201ff")).unwrap()).unwrap(), vec![0xff]);
        assert!(integer(one(&h("0200")).unwrap()).is_err());
        assert!(integer(one(&h("02020001")).unwrap()).is_err());
        assert!(integer(one(&h("0202ff80")).unwrap()).is_err());
        assert!(integer(one(&h("040141")).unwrap()).is_err());

        assert_eq!(bit_string(one(&h("030400414243")).unwrap()).unwrap(), b"ABC");
        assert_eq!(bit_string(one(&h("03020480")).unwrap()).unwrap(), &[0x80]);
        assert!(bit_string(one(&h("0300")).unwrap()).is_err());
        assert!(bit_string(one(&h("03020800")).unwrap()).is_err());
        assert!(bit_string(one(&h("03020101")).unwrap()).is_err());
        assert!(bit_string(one(&h("030101")).unwrap()).is_err());
    }

    #[test]
    fn oid_vectors_and_rejections() {
        assert_eq!(oid(one(&h("06092a864886f70d01010b")).unwrap()).unwrap(),
                   "1.2.840.113549.1.1.11");
        assert_eq!(oid(one(&h("0603550403")).unwrap()).unwrap(), "2.5.4.3");
        assert_eq!(oid(one(&h("06032a0304")).unwrap()).unwrap(), "1.2.3.4");
        assert_eq!(oid(one(&h("06022b0c")).unwrap()).unwrap(), "1.3.12");
        assert_eq!(oid(one(&h("06025100")).unwrap()).unwrap(), "2.1.0");
        assert_eq!(oid(one(&h("06058837876703")).unwrap()).unwrap(), "2.999.999.3");
        assert!(oid(one(&h("0600")).unwrap()).is_err());
        assert!(oid(one(&h("06022a81")).unwrap()).is_err());
        assert!(oid(one(&h("0603800102")).unwrap()).is_err());
        let mut huge_arc = vec![0xff; 9];
        huge_arc.push(0x7f);
        assert!(oid(one(&wrap(0x06, &huge_arc)).unwrap()).is_err());
        assert!(oid(one(&h("02012a")).unwrap()).is_err());
    }

    #[test]
    fn sequence_set_and_any_helpers() {
        let seq_data = h("3006020101020102");
        let seq = sequence(&seq_data).unwrap();
        assert_eq!(sequence_elements(seq).unwrap().len(), 2);
        assert!(sequence(&h("3100")).is_err());
        let bad_seq = h("3001ff");
        assert!(sequence_elements(sequence(&bad_seq).unwrap()).is_err());

        let set_data = h("3106020101020102");
        let set_tlv = set(&set_data).unwrap();
        assert_eq!(set_elements(set_tlv).unwrap().len(), 2);
        let unsorted = h("3106020102020101");
        assert!(set_elements(set(&unsorted).unwrap()).is_err());
        assert!(set(&h("3000")).is_err());

        let tagged_data = h("020101ff");
        let (t, rest) = tagged(&tagged_data, 0x02).unwrap();
        assert_eq!(t.val, &[0x01]);
        assert_eq!(rest, &[0xff]);
        assert!(tagged(&h("020101"), 0x05).is_err());
        assert!(expect(one(&h("0500")).unwrap(), 0x30).is_err());

        assert!(boolean(one(&h("0101ff")).unwrap()).unwrap());
        assert!(!boolean(one(&h("010100")).unwrap()).unwrap());
        assert!(boolean(one(&h("010101")).unwrap()).is_err());
        assert!(null(one(&h("0500")).unwrap()).is_ok());
        assert!(null(one(&h("050100")).unwrap()).is_err());
        assert_eq!(octet_string(one(&h("0400")).unwrap()).unwrap(), b"");
    }

    #[test]
    fn times_are_strict() {
        assert!(time(one(&h("170d3236313132323130303030305a")).unwrap()).unwrap() > 1_700_000_000);
        assert!(time(one(&h("180f32303236313132373132303030305a")).unwrap()).unwrap() > 1_700_000_000);

        for bad in ["26111210000Z", "261112100000z", "261112100000+", "261312100000Z",
                    "261132100000Z", "261112250000Z", "261112106100Z", "26111210000xZ"] {
            assert!(time(one(&wrap(0x17, bad.as_bytes())).unwrap()).is_err(), "{bad}");
        }
        assert!(time(one(&wrap(0x18, b"20261127120000.5Z")).unwrap()).is_err());
        assert!(time(one(&wrap(0x18, b"20260230120000Z")).unwrap()).is_err());
        assert!(time(one(&wrap(0x02, b"261112100000Z")).unwrap()).is_err());
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        for a in 0u8..=255 {
            for b in 0u8..=255 {
                let data = [a, b];
                let _ = read(&data);
                let _ = children(&data);
                if let Ok((t, _)) = read(&data) {
                    let _ = integer(t);
                    let _ = bit_string(t);
                    let _ = oid(t);
                    let _ = time(t);
                }
            }
        }
        let mut state = 0x1234_5678u32;
        for _ in 0..4096 {
            let len = (state as usize % 48) + 1;
            let mut buf = vec![0u8; len];
            for byte in &mut buf {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *byte = (state >> 24) as u8;
            }
            let _ = children(&buf);
        }
    }
}
