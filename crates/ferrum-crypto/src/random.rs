//! Random bytes from the OS CSPRNG; no dependency on `getrandom`.

use std::fs::File;
use std::io::Read;

pub fn fill(dest: &mut [u8]) -> std::io::Result<()> {
    let mut f = File::open("/dev/urandom")?;
    f.read_exact(dest)
}

pub fn bytes(n: usize) -> std::io::Result<Vec<u8>> {
    let mut v = vec![0u8; n];
    fill(&mut v)?;
    Ok(v)
}
