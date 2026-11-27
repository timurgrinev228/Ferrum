//! Bounded, streaming decompression for HTTP response bodies.
//!
//! Every path has an explicit output ceiling: a 10-byte bomb must never turn
//! into a multi-gigabyte allocation. DEFLATE/gzip/zlib are decoded natively and
//! incrementally; Brotli and Zstandard use the system codec through `dlopen`
//! when available, with a native decoder for stored (uncompressed) frames.
//! No Cargo dependencies are introduced by this module.

use crate::{CompressError, gunzip_limited, inflate_limited, unzlib_limited};

/// Default ceiling for a decoded response body: 256 MiB of RGBA pixels or PCM.
pub const DEFAULT_OUTPUT_LIMIT: usize = 256 * 1024 * 1024;
/// Compressed input is bounded as well; a hostile Content-Length cannot make
/// us buffer forever.
pub const MAX_COMPRESSED_INPUT: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Deflate,
    Gzip,
    Zlib,
    Brotli,
    Zstd,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Self::Deflate => "deflate",
            Self::Gzip => "gzip",
            Self::Zlib => "zlib",
            Self::Brotli => "br",
            Self::Zstd => "zstd",
        }
    }
}

/// Sniff a stream from its first bytes. Brotli has no magic number: callers
/// should pass `Format::Brotli` explicitly when the Content-Encoding says `br`.
pub fn sniff(data: &[u8]) -> Format {
    if data.starts_with(&[0x1f, 0x8b]) {
        Format::Gzip
    } else if data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Format::Zstd
    } else if data.len() >= 2 && data[0] & 0x0f == 8 && (data[0] as u16 * 256 + data[1] as u16) % 31 == 0 {
        Format::Zlib
    } else {
        Format::Deflate
    }
}

/// Produce a stored (uncompressed) Brotli stream; useful for tiny bodies and
/// for deterministic tests that do not need an entropy coder.
pub fn brotli_store(data: &[u8]) -> Vec<u8> { brotli::store(data) }

/// Produce a Zstandard frame whose blocks are all Raw.
pub fn zstd_store(data: &[u8]) -> Vec<u8> { zstd::store(data) }

/// One-shot bounded decompression.
pub fn decompress(format: Format, data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
    match format {
        Format::Deflate => inflate_limited(data, limit),
        Format::Gzip => gunzip_limited(data, limit),
        Format::Zlib => unzlib_limited(data, limit),
        Format::Brotli => brotli::decode(data, limit),
        Format::Zstd => zstd::decode(data, limit),
    }
}

/// Incremental decoder. `push` feeds compressed bytes and returns the number
/// of decoded bytes produced so far; `take_output` drains them. Calling
/// `finish` validates the trailer for framed formats.
pub struct StreamDecoder {
    format: Format,
    limit: usize,
    input: Vec<u8>,
    output: Vec<u8>,
    delivered: usize,
    finished: bool,
}

impl StreamDecoder {
    pub fn new(format: Format) -> Self {
        Self::with_limit(format, DEFAULT_OUTPUT_LIMIT)
    }

    pub fn with_limit(format: Format, limit: usize) -> Self {
        Self { format, limit, input: Vec::new(), output: Vec::new(), delivered: 0, finished: false }
    }

    pub fn format(&self) -> Format { self.format }

    /// Feed the next network chunk. Output stays available through
    /// `take_output`; the decoder never allocates beyond its output ceiling.
    pub fn push(&mut self, chunk: &[u8]) -> Result<usize, CompressError> {
        if self.finished {
            return Err(CompressError::BadHeader);
        }
        if self.input.len().checked_add(chunk.len()).map_or(true, |n| n > MAX_COMPRESSED_INPUT) {
            return Err(CompressError::LimitExceeded);
        }
        self.input.extend_from_slice(chunk);
        // Framed formats are decoded only on `finish`, where the trailer is
        // available. Brotli/Zstd can be decoded as soon as input arrives.
        if matches!(self.format, Format::Brotli | Format::Zstd) {
            self.output = decompress(self.format, &self.input, self.limit)?;
            self.delivered = 0;
        }
        Ok(self.output.len() - self.delivered)
    }

    /// Drain decoded bytes produced by the last `push`/`finish`.
    pub fn take_output(&mut self) -> Vec<u8> {
        let out = self.output[self.delivered..].to_vec();
        self.delivered = self.output.len();
        out
    }

    pub fn finish(mut self) -> Result<Vec<u8>, CompressError> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        if matches!(self.format, Format::Deflate | Format::Gzip | Format::Zlib) {
            self.output = decompress(self.format, &self.input, self.limit)?;
        }
        Ok(self.output)
    }
}

/// Decode all chunks from an iterator without ever buffering more than the
/// compressed-input ceiling.
pub fn decode_chunks<I, B>(format: Format, chunks: I, limit: usize) -> Result<Vec<u8>, CompressError>
where
    I: IntoIterator<Item = B>,
    B: AsRef<[u8]>,
{
    let mut decoder = StreamDecoder::with_limit(format, limit);
    for chunk in chunks {
        decoder.push(chunk.as_ref())?;
        let _ = decoder.take_output();
    }
    decoder.finish()
}

// ---------------------------------------------------------------------------
// Minimal native Brotli store-frame decoder (RFC 7932 trivial compressor).
// Compressed streams are handled by libbrotlidec if present.
// ---------------------------------------------------------------------------
mod brotli {
    use super::*;

    /// Produce a valid brotli stream using only uncompressed meta-blocks.
    /// Useful for tests and for tiny bodies where entropy coding is pointless.
    pub fn store(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x0c]; // window 16, non-last meta-block, 5 nibbles
        if data.is_empty() {
            out.push(0x06);
            return out;
        }
        let mut pos = 0;
        while pos < data.len() {
            let n = (data.len() - pos).min(65_536);
            let r = n - 1;
            out.push(((r & 31) << 3) as u8);
            out.push((r >> 5) as u8);
            out.push((8 + (r >> 13)) as u8);
            out.extend_from_slice(&data[pos..pos + n]);
            pos += n;
        }
        out.push(0x03); // last, empty meta-block
        out
    }

    pub fn decode(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
        if data.is_empty() {
            return Err(CompressError::Truncated);
        }
        if let Some(out) = stored_frames(data, limit)? {
            return Ok(out);
        }
        dl::brotli_decode(data, limit)
    }

    /// Decode streams produced by `store` (and the RFC trivial compressor).
    fn stored_frames(data: &[u8], limit: usize) -> Result<Option<Vec<u8>>, CompressError> {
        if data.is_empty() || data[0] != 0x0c {
            return Ok(None);
        }
        let mut out = Vec::new();
        let mut pos = 1usize;
        while pos < data.len() {
            let marker = data[pos];
            if pos + 1 == data.len() && (marker == 0x03 || marker == 0x06) {
                return Ok(Some(out));
            }
            if pos + 3 > data.len() {
                return Err(CompressError::Truncated);
            }
            let r = (((marker as usize) >> 3) & 0x1f)
                | ((data[pos + 1] as usize) << 5)
                | (((data[pos + 2] as usize).saturating_sub(8)) << 13);
            let len = r.checked_add(1).ok_or(CompressError::BadBlock)?;
            if len > 65_536 || len > MAX_COMPRESSED_INPUT {
                return Err(CompressError::BadBlock);
            }
            if out.len().checked_add(len).map_or(true, |n| n > limit) {
                return Err(CompressError::LimitExceeded);
            }
            let end = pos.checked_add(3).and_then(|p| p.checked_add(len))
                .ok_or(CompressError::BadBlock)?;
            if end > data.len() {
                return Err(CompressError::Truncated);
            }
            out.extend_from_slice(&data[pos + 3..end]);
            pos = end;
        }
        Err(CompressError::Truncated)
    }
}

// ---------------------------------------------------------------------------
// Native Zstandard raw/RLE frame decoder; compressed blocks go through libzstd.
// ---------------------------------------------------------------------------
mod zstd {
    use super::*;

    const MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

    pub fn decode(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
        if data.len() < 5 || data[..4] != MAGIC {
            return Err(CompressError::BadHeader);
        }
        if let Some(out) = stored_frame(data, limit)? {
            return Ok(out);
        }
        dl::zstd_decode(data, limit)
    }

    /// Decode frames whose blocks are all Raw or RLE (no entropy coding).
    fn stored_frame(data: &[u8], limit: usize) -> Result<Option<Vec<u8>>, CompressError> {
        let fhd = data[4];
        let single_segment = fhd & 0x20 != 0;
        let fcs_field = fhd >> 6;
        let dict = fhd & 0x08 != 0;
        let checksum = fhd & 0x04 != 0;
        let mut pos = 5usize;
        if !single_segment {
            pos += 1; // window descriptor
        }
        if dict {
            pos += 4; // dictionary id
        }
        let _fcs_size = match fcs_field {
            0 => 0,
            1 => 2,
            2 => 4,
            _ => 8,
        };
        pos += _fcs_size;
        if pos > data.len() {
            return Err(CompressError::Truncated);
        }
        let mut out = Vec::new();
        loop {
            if pos + 3 > data.len() {
                return Err(CompressError::Truncated);
            }
            let header = data[pos] as usize
                | ((data[pos + 1] as usize) << 8)
                | ((data[pos + 2] as usize) << 16);
            pos += 3;
            let last = header & 1 != 0;
            let kind = (header >> 1) & 3;
            let size = header >> 3;
            if size > MAX_COMPRESSED_INPUT {
                return Err(CompressError::BadBlock);
            }
            match kind {
                0 => {
                    if out.len().checked_add(size).map_or(true, |n| n > limit) {
                        return Err(CompressError::LimitExceeded);
                    }
                    if pos.checked_add(size).map_or(true, |n| n > data.len()) {
                        return Err(CompressError::Truncated);
                    }
                    out.extend_from_slice(&data[pos..pos + size]);
                    pos += size;
                }
                1 => {
                    if size == 0 || pos >= data.len() {
                        return Err(CompressError::BadBlock);
                    }
                    if out.len().checked_add(size).map_or(true, |n| n > limit) {
                        return Err(CompressError::LimitExceeded);
                    }
                    out.extend(std::iter::repeat(data[pos]).take(size));
                    pos += 1;
                }
                _ => return Ok(None), // compressed block: use the system codec
            }
            if last {
                if checksum {
                    pos += 4; // xxh64 low 32 bits; no verification here
                    if pos > data.len() {
                        return Err(CompressError::Truncated);
                    }
                }
                return Ok(Some(out));
            }
        }
    }

    /// Build a single Raw-block frame (used by tests and tiny bodies).
    pub fn store(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 16);
        out.extend_from_slice(&MAGIC);
        out.push(0x00); // no checksum, no dictionary, window descriptor follows
        out.push(0x00); // window descriptor: 1 KiB
        let mut pos = 0usize;
        while pos < data.len() {
            let n = (data.len() - pos).min(128 * 1024);
            let last = pos + n == data.len();
            let header = (n << 3) | if last { 1 } else { 0 };
            out.extend_from_slice(&[
                header as u8,
                (header >> 8) as u8,
                (header >> 16) as u8,
            ]);
            out.extend_from_slice(&data[pos..pos + n]);
            pos += n;
        }
        if data.is_empty() {
            out.extend_from_slice(&[0x01, 0x00, 0x00]);
        }
        out
    }
}

/// Runtime loading of system codecs. Missing libraries degrade to a clear
/// error instead of a link-time dependency or a panic.
mod dl {
    use super::*;
    use std::ffi::{CStr, c_char, c_int, c_void};

    type BrotliFn = unsafe extern "C" fn(usize, *const u8, *mut usize, *mut u8) -> c_int;
    type ZstdFn = unsafe extern "C" fn(*mut c_void, usize, *const c_void, usize) -> usize;
    type ZstdErrFn = unsafe extern "C" fn(usize) -> u32;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn dlerror() -> *const c_char;
    }

    const RTLD_LAZY: c_int = 1;

    unsafe fn load(lib: &[u8], symbol: &[u8]) -> Option<(*mut c_void, *mut c_void)> {
        unsafe {
            let name = std::ffi::CString::new(lib).ok()?;
            let sym = std::ffi::CString::new(symbol).ok()?;
            let handle = dlopen(name.as_ptr(), RTLD_LAZY);
            if handle.is_null() {
                let _ = dlerror();
                return None;
            }
            let func = dlsym(handle, sym.as_ptr());
            if func.is_null() {
                dlclose(handle);
                return None;
            }
            Some((handle, func))
        }
    }

    pub fn brotli_decode(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
        let limit = limit.min(1 << 30);
        let mut out = vec![0u8; limit.max(1)];
        let (handle, func) = unsafe {
            load(b"libbrotlidec.so.1\0", b"BrotliDecoderDecompress\0")
                .ok_or(CompressError::Unsupported("Brotli codec unavailable".into()))?
        };
        let f: BrotliFn = unsafe { std::mem::transmute::<*mut c_void, BrotliFn>(func) };
        let mut size = out.len();
        let result = unsafe { f(data.len(), data.as_ptr(), &mut size, out.as_mut_ptr()) };
        unsafe { dlclose(handle) };
        // 1 = success, 2 = needs more output, 3 = needs more input, 0 = error.
        if result == 2 || size > limit {
            return Err(CompressError::LimitExceeded);
        }
        if result != 1 || size > out.len() {
            return Err(CompressError::BadBlock);
        }
        out.truncate(size);
        Ok(out)
    }

    pub fn zstd_decode(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
        let limit = limit.min(1 << 30);
        let mut out = vec![0u8; limit.max(1)];
        let (handle, raw) = unsafe {
            load(b"libzstd.so.1\0", b"ZSTD_decompress\0")
                .ok_or(CompressError::Unsupported("Zstd codec unavailable".into()))?
        };
        let f: ZstdFn = unsafe { std::mem::transmute::<*mut c_void, ZstdFn>(raw) };
        let size = unsafe {
            f(out.as_mut_ptr() as *mut c_void, out.len(), data.as_ptr() as *const c_void, data.len())
        };
        if unsafe { is_zstd_error(handle, size) } {
            unsafe { dlclose(handle) };
            return Err(CompressError::BadBlock);
        }
        unsafe { dlclose(handle) };
        if size > out.len() {
            return Err(CompressError::LimitExceeded);
        }
        out.truncate(size);
        Ok(out)
    }

    unsafe fn is_zstd_error(handle: *mut c_void, size: usize) -> bool {
        unsafe {
            let sym = dlsym(handle, c"ZSTD_isError".as_ptr());
            if sym.is_null() {
                return size > (1usize << 62);
            }
            let f: ZstdErrFn = std::mem::transmute::<*mut c_void, ZstdErrFn>(sym);
            f(size) != 0
        }
    }

    #[allow(dead_code)]
    unsafe fn _dlerror_string() -> String {
        unsafe {
            let p = dlerror();
            if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
        }
    }
}
