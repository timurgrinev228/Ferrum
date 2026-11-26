//! RSA signature verification (PKCS#1 v1.5 and PSS) with in-house bigint + SHA-256.

use crate::asn1::{self, DerError};
use crate::bigint::Big;
use crate::kdf::constant_time_eq;
use crate::sha256::{Sha256, sha256};

#[derive(Clone, Debug)]
pub struct RsaPublicKey { pub n: Big, pub e: Big, pub bits: usize }

impl RsaPublicKey {
    pub fn from_spki(spki: &[u8]) -> Result<Self, DerError> {
        let spki = asn1::one(spki)?;
        if spki.tag != 0x30 { return Err(DerError("SPKI not SEQUENCE")); }
        let parts = asn1::children(spki.val)?;
        if parts.len() < 2 { return Err(DerError("SPKI parts")); }
        let alg = asn1::children(parts[0].val)?;
        let alg_oid = asn1::oid(alg.first().copied().ok_or(DerError("algorithm OID"))?)?;
        if alg_oid != "1.2.840.113549.1.1.1" && alg_oid != "1.2.840.113549.1.1.10" {
            return Err(DerError("not RSA"));
        }
        let key_bits = asn1::bit_string(parts[1])?;
        let pk = asn1::one(key_bits)?;
        let nums = asn1::children(pk.val)?;
        if nums.len() < 2 { return Err(DerError("RSA key parts")); }
        let n = Big::from_bytes_be(&asn1::integer(nums[0])?);
        let e = Big::from_bytes_be(&asn1::integer(nums[1])?);
        let bits = n.bit_len();
        Ok(Self { n, e, bits })
    }

    fn em(&self, sig: &[u8]) -> Vec<u8> {
        if sig.len() != (self.bits + 7) / 8 { return Vec::new(); }
        let s = Big::from_bytes_be(sig);
        let m = s.modpow(&self.e, &self.n);
        m.to_bytes_be_pad(sig.len())
    }

    pub fn verify_pkcs1v15_sha256(&self, msg: &[u8], sig: &[u8]) -> bool {
        let em = self.em(sig);
        if em.len() < 11 || em[0] != 0 || em[1] != 1 { return false; }
        let sep = em.iter().position(|&b| b == 0).unwrap_or(0);
        if sep < 10 || em[2..sep].iter().any(|&b| b != 0xff) { return false; }
        let digest_info = sha256_digest_info(&sha256(msg));
        constant_time_eq(&em[sep + 1..], &digest_info)
    }

    pub fn verify_pss_sha256(&self, msg: &[u8], sig: &[u8], salt_len: usize) -> bool {
        let em = self.em(sig);
        let hlen = 32;
        if em.len() < hlen + 2 { return false; }
        let last = *em.last().unwrap();
        if last != 0xbc { return false; }
        let (masked_db, h) = em.split_at(em.len() - 1 - hlen);
        let mask = mgf1(&h[..hlen], masked_db.len());
        let mut db: Vec<u8> = masked_db.iter().zip(&mask).map(|(a, b)| a ^ b).collect();
        // EMSA-PSS-VERIFY: clear the unused top bits of DB (8*emLen - emBits).
        let em_bits = self.bits.saturating_sub(1);
        let excess = em.len() * 8 - em_bits;
        if excess > 0 && !db.is_empty() { db[0] &= 0xffu8 >> excess.min(8); }
        // DB = PS || 0x01 || salt (the hash H is separate, not part of DB).
        let expected_zeros = db.len().checked_sub(salt_len + 1);
        let Some(n) = expected_zeros else { return false; };
        if db[..n].iter().any(|&b| b != 0) || db[n] != 1 { return false; }
        let salt = &db[n + 1..n + 1 + salt_len];
        let mut m = vec![0u8; 8];
        m.extend_from_slice(&sha256(msg));
        m.extend_from_slice(salt);
        constant_time_eq(&sha256(&m)[..], &h[..hlen])
    }
}

pub fn sha256_digest_info(digest: &[u8]) -> Vec<u8> {
    // DigestInfo ::= SEQUENCE { AlgorithmIdentifier(SHA-256, NULL), OCTET STRING }
    let prefix = [
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
        0x05, 0x00, 0x04, 0x20,
    ];
    let mut out = prefix.to_vec();
    out.extend_from_slice(digest);
    out
}

pub fn mgf1(seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut counter = 0u32;
    while out.len() < len {
        let mut h = Sha256::new();
        h.update(seed);
        h.update(&counter.to_be_bytes());
        out.extend_from_slice(&h.finish());
        counter += 1;
    }
    out.truncate(len);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;
    #[test]
    fn pss_helper() {
        // Sanity: MGF1 is deterministic and prefix-free in the counter.
        assert_eq!(mgf1(b"seed", 32), mgf1(b"seed", 32));
        assert_eq!(mgf1(b"seed", 32).len(), 32);
        assert_ne!(mgf1(b"seed", 32), mgf1(b"seed2", 32));
        let _ = hex_decode("00");
    }
}
