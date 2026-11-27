//! SHA-224 / SHA-256 implementation (FIPS 180-4), no dependencies.

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const H256: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];
const H224: [u32; 8] = [
    0xc1059ed8, 0x367cd507, 0x3070dd17, 0xf70e5939, 0xffc00b31, 0x68581511, 0x64f98fa7, 0xbefa4fa4,
];

#[derive(Clone)]
struct Engine {
    state: [u32; 8],
    buf: [u8; 64],
    used: usize,
    len: u64,
    out_len: usize,
}

impl Engine {
    fn new(out_len: usize) -> Self {
        let state = if out_len == 28 { H224 } else { H256 };
        Self { state, buf: [0; 64], used: 0, len: 0, out_len }
    }
    fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if self.used > 0 {
            let n = (64 - self.used).min(data.len());
            self.buf[self.used..self.used + n].copy_from_slice(&data[..n]);
            self.used += n;
            data = &data[n..];
            if self.used == 64 {
                let block = self.buf;
                self.compress(&block);
                self.used = 0;
            }
        }
        while data.len() >= 64 {
            self.compress(data[..64].try_into().unwrap());
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.used = data.len();
        }
    }
    fn compress(&mut self, block: &[u8; 64]) {
        macro_rules! load {
            ($w:expr, $b:expr, $i:literal) => {{
                let o = $i * 4;
                $w[$i] = u32::from_be_bytes([$b[o], $b[o + 1], $b[o + 2], $b[o + 3]]);
            }};
        }
        macro_rules! sched {
            ($w:expr, $i:literal) => {{
                let x = $w[$i - 15];
                let y = $w[$i - 2];
                let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
                let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
                $w[$i] = $w[$i - 16].wrapping_add(s0).wrapping_add($w[$i - 7]).wrapping_add(s1);
            }};
        }
        macro_rules! round {
            ($v:expr, $w:expr, $i:literal) => {{
                let s1 = $v[4].rotate_right(6) ^ $v[4].rotate_right(11) ^ $v[4].rotate_right(25);
                let ch = ($v[4] & $v[5]) ^ ((!$v[4]) & $v[6]);
                let t1 = $v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[$i]).wrapping_add($w[$i]);
                let s0 = $v[0].rotate_right(2) ^ $v[0].rotate_right(13) ^ $v[0].rotate_right(22);
                let maj = ($v[0] & $v[1]) ^ ($v[0] & $v[2]) ^ ($v[1] & $v[2]);
                let t2 = s0.wrapping_add(maj);
                $v[7] = $v[6];
                $v[6] = $v[5];
                $v[5] = $v[4];
                $v[4] = $v[3].wrapping_add(t1);
                $v[3] = $v[2];
                $v[2] = $v[1];
                $v[1] = $v[0];
                $v[0] = t1.wrapping_add(t2);
            }};
        }
        let mut w = [0u32; 64];
        load!(w, block, 0);
        load!(w, block, 1);
        load!(w, block, 2);
        load!(w, block, 3);
        load!(w, block, 4);
        load!(w, block, 5);
        load!(w, block, 6);
        load!(w, block, 7);
        load!(w, block, 8);
        load!(w, block, 9);
        load!(w, block, 10);
        load!(w, block, 11);
        load!(w, block, 12);
        load!(w, block, 13);
        load!(w, block, 14);
        load!(w, block, 15);
        sched!(w, 16);
        sched!(w, 17);
        sched!(w, 18);
        sched!(w, 19);
        sched!(w, 20);
        sched!(w, 21);
        sched!(w, 22);
        sched!(w, 23);
        sched!(w, 24);
        sched!(w, 25);
        sched!(w, 26);
        sched!(w, 27);
        sched!(w, 28);
        sched!(w, 29);
        sched!(w, 30);
        sched!(w, 31);
        sched!(w, 32);
        sched!(w, 33);
        sched!(w, 34);
        sched!(w, 35);
        sched!(w, 36);
        sched!(w, 37);
        sched!(w, 38);
        sched!(w, 39);
        sched!(w, 40);
        sched!(w, 41);
        sched!(w, 42);
        sched!(w, 43);
        sched!(w, 44);
        sched!(w, 45);
        sched!(w, 46);
        sched!(w, 47);
        sched!(w, 48);
        sched!(w, 49);
        sched!(w, 50);
        sched!(w, 51);
        sched!(w, 52);
        sched!(w, 53);
        sched!(w, 54);
        sched!(w, 55);
        sched!(w, 56);
        sched!(w, 57);
        sched!(w, 58);
        sched!(w, 59);
        sched!(w, 60);
        sched!(w, 61);
        sched!(w, 62);
        sched!(w, 63);
        let mut v = self.state;
        round!(v, w, 0);
        round!(v, w, 1);
        round!(v, w, 2);
        round!(v, w, 3);
        round!(v, w, 4);
        round!(v, w, 5);
        round!(v, w, 6);
        round!(v, w, 7);
        round!(v, w, 8);
        round!(v, w, 9);
        round!(v, w, 10);
        round!(v, w, 11);
        round!(v, w, 12);
        round!(v, w, 13);
        round!(v, w, 14);
        round!(v, w, 15);
        round!(v, w, 16);
        round!(v, w, 17);
        round!(v, w, 18);
        round!(v, w, 19);
        round!(v, w, 20);
        round!(v, w, 21);
        round!(v, w, 22);
        round!(v, w, 23);
        round!(v, w, 24);
        round!(v, w, 25);
        round!(v, w, 26);
        round!(v, w, 27);
        round!(v, w, 28);
        round!(v, w, 29);
        round!(v, w, 30);
        round!(v, w, 31);
        round!(v, w, 32);
        round!(v, w, 33);
        round!(v, w, 34);
        round!(v, w, 35);
        round!(v, w, 36);
        round!(v, w, 37);
        round!(v, w, 38);
        round!(v, w, 39);
        round!(v, w, 40);
        round!(v, w, 41);
        round!(v, w, 42);
        round!(v, w, 43);
        round!(v, w, 44);
        round!(v, w, 45);
        round!(v, w, 46);
        round!(v, w, 47);
        round!(v, w, 48);
        round!(v, w, 49);
        round!(v, w, 50);
        round!(v, w, 51);
        round!(v, w, 52);
        round!(v, w, 53);
        round!(v, w, 54);
        round!(v, w, 55);
        round!(v, w, 56);
        round!(v, w, 57);
        round!(v, w, 58);
        round!(v, w, 59);
        round!(v, w, 60);
        round!(v, w, 61);
        round!(v, w, 62);
        round!(v, w, 63);
        v[0] = self.state[0].wrapping_add(v[0]);
        v[1] = self.state[1].wrapping_add(v[1]);
        v[2] = self.state[2].wrapping_add(v[2]);
        v[3] = self.state[3].wrapping_add(v[3]);
        v[4] = self.state[4].wrapping_add(v[4]);
        v[5] = self.state[5].wrapping_add(v[5]);
        v[6] = self.state[6].wrapping_add(v[6]);
        v[7] = self.state[7].wrapping_add(v[7]);
        self.state = v;
    }
    fn finish(mut self) -> Vec<u8> {
        let bit_len = self.len.wrapping_mul(8);
        self.buf[self.used] = 0x80;
        self.used += 1;
        if self.used > 56 {
            self.buf[self.used..].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.used = 0;
        }
        self.buf[self.used..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = Vec::with_capacity(self.out_len);
        for w in self.state {
            out.extend_from_slice(&w.to_be_bytes());
        }
        out.truncate(self.out_len);
        out
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut e = Engine::new(32);
    e.update(data);
    e.finish().try_into().unwrap()
}
pub fn sha224(data: &[u8]) -> [u8; 28] {
    let mut e = Engine::new(28);
    e.update(data);
    e.finish().try_into().unwrap()
}

#[derive(Clone)]
pub struct Sha256(Engine);
impl Sha256 {
    pub fn new() -> Self { Self(Engine::new(32)) }
    pub fn update(&mut self, data: &[u8]) { self.0.update(data) }
    pub fn finish(self) -> [u8; 32] { self.0.finish().try_into().unwrap() }
}
impl Default for Sha256 { fn default() -> Self { Self::new() } }

pub fn hex(data: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(data.len() * 2);
    for &b in data {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vectors() {
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&sha224(b"abc")), "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7");
        let long = vec![b'a'; 1_000_000];
        assert_eq!(hex(&Sha256::new().chain_and_finish(&long)), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }
}
#[cfg(test)]
impl Sha256 {
    fn chain_and_finish(mut self, data: &[u8]) -> [u8; 32] { self.update(data); self.finish() }
}
