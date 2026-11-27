//! OS CSPRNG: a cached `/dev/urandom` handle with a `getrandom(2)` fallback.
//!
//! All failures are reported as `io::Error`; no path here panics.

use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read};
use std::sync::{Mutex, MutexGuard};

/// One handle reused across calls; reopened once if it goes stale.
static URANDOM: Mutex<Option<File>> = Mutex::new(None);

fn lock(slot: &Mutex<Option<File>>) -> MutexGuard<'_, Option<File>> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Read from the cached handle. Returns false on any error so the caller
/// can fall through to the syscall source.
fn from_urandom(dest: &mut [u8]) -> bool {
    let mut guard = lock(&URANDOM);
    if guard.is_none() {
        *guard = File::open("/dev/urandom").ok();
    }
    for _ in 0..2 {
        let Some(f) = guard.as_mut() else { break };
        if f.read_exact(dest).is_ok() {
            return true;
        }
        *guard = File::open("/dev/urandom").ok();
    }
    false
}

/// Fill `dest` with cryptographically secure random bytes.
pub fn fill(dest: &mut [u8]) -> io::Result<()> {
    if dest.is_empty() {
        return Ok(());
    }
    if from_urandom(dest) {
        return Ok(());
    }
    getrandom_fill(dest)
}

/// Return `n` cryptographically secure random bytes.
pub fn bytes(n: usize) -> io::Result<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| {
        io::Error::new(io::ErrorKind::OutOfMemory, "random::bytes: allocation failed")
    })?;
    v.resize(n, 0);
    fill(&mut v)?;
    Ok(v)
}

#[cfg(target_os = "linux")]
fn getrandom_fill(dest: &mut [u8]) -> io::Result<()> {
    unsafe extern "C" {
        fn getrandom(buf: *mut c_void, buflen: usize, flags: u32) -> isize;
    }
    let mut off = 0usize;
    while off < dest.len() {
        let n = unsafe {
            getrandom(
                dest.as_mut_ptr().add(off).cast::<c_void>(),
                dest.len() - off,
                0,
            )
        };
        if n > 0 {
            off += n as usize;
        } else if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "getrandom returned 0",
            ));
        } else {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn getrandom_fill(dest: &mut [u8]) -> io::Result<()> {
    File::open("/dev/random")?.read_exact(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_writes_entropy() {
        let mut buf = [0u8; 128];
        fill(&mut buf).expect("fill failed");
        assert!(buf.iter().any(|&b| b != 0));
    }

    #[test]
    fn bytes_has_requested_length() {
        assert_eq!(bytes(0).expect("bytes(0)"), Vec::<u8>::new());
        assert_eq!(bytes(37).expect("bytes(37)").len(), 37);
    }

    #[test]
    fn calls_differ() {
        let a = bytes(32).expect("first");
        let b = bytes(32).expect("second");
        assert_ne!(a, b);
    }

    #[test]
    fn empty_fill_is_ok() {
        fill(&mut []).expect("empty fill");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn syscall_fallback_works() {
        let mut buf = [0u8; 64];
        getrandom_fill(&mut buf).expect("getrandom fallback failed");
        assert!(buf.iter().any(|&b| b != 0));
    }

    #[test]
    fn concurrent_fills_are_independent() {
        let handles: Vec<_> = (0..4)
            .map(|_| std::thread::spawn(|| bytes(32).expect("thread fill")))
            .collect();
        let mut seen: Vec<Vec<u8>> = Vec::new();
        for h in handles {
            seen.push(h.join().expect("thread panicked"));
        }
        for i in 1..seen.len() {
            assert_ne!(seen[0], seen[i]);
        }
    }
}
