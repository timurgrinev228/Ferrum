//! Minimal DER reader (ASN.1) sufficient for X.509 and PKCS#1/8.

#[derive(Debug, Clone, Copy)]
pub struct Tlv<'a> {
    pub tag: u8,
    pub val: &'a [u8],
    pub raw: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerError(pub &'static str);
impl std::fmt::Display for DerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "DER: {}", self.0) }
}
impl std::error::Error for DerError {}

pub fn read(data: &[u8]) -> Result<(Tlv<'_>, &[u8]), DerError> {
    if data.len() < 2 { return Err(DerError("short TLV")); }
    let tag = data[0];
    let (len, head) = if data[1] & 0x80 == 0 {
        (data[1] as usize, 2)
    } else {
        let n = (data[1] & 0x7f) as usize;
        if n == 0 || n > 4 || data.len() < 2 + n { return Err(DerError("bad length")); }
        let mut len = 0usize;
        for &b in &data[2..2 + n] { len = (len << 8) | b as usize; }
        (len, 2 + n)
    };
    if head + len > data.len() { return Err(DerError("truncated")); }
    Ok((Tlv { tag, val: &data[head..head + len], raw: &data[..head + len] }, &data[head + len..]))
}

pub fn one(data: &[u8]) -> Result<Tlv<'_>, DerError> {
    let (t, rest) = read(data)?;
    if !rest.is_empty() { return Err(DerError("trailing bytes")); }
    Ok(t)
}

pub fn children(mut data: &[u8]) -> Result<Vec<Tlv<'_>>, DerError> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let (t, rest) = read(data)?;
        out.push(t);
        data = rest;
    }
    Ok(out)
}

pub fn integer(t: Tlv<'_>) -> Result<Vec<u8>, DerError> {
    if t.tag != 0x02 { return Err(DerError("not INTEGER")); }
    Ok(t.val.to_vec())
}

pub fn bit_string(t: Tlv<'_>) -> Result<&[u8], DerError> {
    if t.tag != 0x03 || t.val.is_empty() { return Err(DerError("not BIT STRING")); }
    if t.val[0] != 0 { return Err(DerError("unused bits")); }
    Ok(&t.val[1..])
}

pub fn oid(t: Tlv<'_>) -> Result<String, DerError> {
    if t.tag != 0x06 || t.val.is_empty() { return Err(DerError("not OID")); }
    let mut out = String::new();
    let first = t.val[0] as u32;
    out.push_str(&(first / 40).min(2).to_string());
    out.push('.');
    out.push_str(&(first % 40 + if first / 40 >= 2 { 40 } else { 0 }).to_string());
    let mut v = 0u64;
    for &b in &t.val[1..] {
        v = (v << 7) | (b & 0x7f) as u64;
        if b & 0x80 == 0 {
            out.push('.');
            out.push_str(&v.to_string());
            v = 0;
        }
    }
    Ok(out)
}

/// Seconds since 1970 (UTC), ignoring the rare leap second.
pub fn time(t: Tlv<'_>) -> Result<i64, DerError> {
    let s = std::str::from_utf8(t.val).map_err(|_| DerError("bad time"))?;
    let (y, mo, d, h, mi, sec) = if t.tag == 0x17 {
        // YYMMDDHHMMSSZ
        if s.len() < 13 { return Err(DerError("short UTCTime")); }
        let y: i32 = s[0..2].parse().map_err(|_| DerError("bad year"))?;
        (if y >= 50 { 1900 + y } else { 2000 + y },
         s[2..4].parse().unwrap_or(0), s[4..6].parse().unwrap_or(0),
         s[6..8].parse().unwrap_or(0), s[8..10].parse().unwrap_or(0), s[10..12].parse().unwrap_or(0))
    } else if t.tag == 0x18 {
        // YYYYMMDDHHMMSSZ
        if s.len() < 15 { return Err(DerError("short GeneralizedTime")); }
        (s[0..4].parse().map_err(|_| DerError("bad year"))?,
         s[4..6].parse().unwrap_or(0), s[6..8].parse().unwrap_or(0),
         s[8..10].parse().unwrap_or(0), s[10..12].parse().unwrap_or(0), s[12..14].parse().unwrap_or(0))
    } else { return Err(DerError("bad time tag")); };
    Ok(days_from_civil(y, mo, d) * 86400 + h as i64 * 3600 + mi as i64 * 60 + sec as i64)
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
    #[test]
    fn oid_and_time() {
        let s = hex_decode("06092a864886f70d01010b").unwrap();
        let t = one(&s).unwrap();
        assert_eq!(oid(t).unwrap(), "1.2.840.113549.1.1.11");
        let time_der = hex_decode("170d3236313132323130303030305a").unwrap();
        let t = one(&time_der).unwrap();
        assert!(time(t).unwrap() > 1_700_000_000);
    }
}
