//! Codec dispatch: images, PCM WAV, MP3 (via ffmpeg), and video posters.

use ferrum_image::{Image, decode as decode_image};
pub mod container;
pub use container::{
    OpusInfo, VideoCodec, VideoInfo, cover_art, find_bytes, mjpeg_poster, mp4_info,
    native_poster, opus_info, video_info, webm_info,
};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Hard ceilings. Broken or hostile files must never exhaust memory.
pub const MAX_INPUT_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_WAV_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_PCM_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_SAMPLES: usize = 32 * 1024 * 1024;
const IO_CHUNK: usize = 64 * 1024;

#[derive(Debug)]
pub enum CodecError { Unsupported(String), Decode(String) }
impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "codec error: {self:?}") }
}
impl std::error::Error for CodecError {}

#[derive(Clone, Debug)]
pub enum Media {
    Image(Image),
    Audio(Audio),
    Video(Video),
}

#[derive(Clone, Debug)]
pub struct Video {
    pub width: usize,
    pub height: usize,
    pub frames: Vec<Image>,
}

#[derive(Clone, Debug)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub samples: Vec<i16>,
}

pub fn sniff(content_type: &str, data: &[u8]) -> &'static str {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("png") || data.starts_with(b"\x89PNG") { return "image/png"; }
    if ct.contains("jpeg") || data.starts_with(&[0xff, 0xd8]) { return "image/jpeg"; }
    if ct.contains("gif") || data.starts_with(b"GIF8") { return "image/gif"; }
    if ct.contains("webp") || (data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP") { return "image/webp"; }
    if ct.contains("bmp") || data.starts_with(b"BM") { return "image/bmp"; }
    if ct.contains("wav") || is_riff_wave(data) { return "audio/wav"; }
    if ct.contains("mpeg") || ct.contains("mp3") || ct.contains("mp4a") { return "audio/mpeg"; }
    if ct.contains("html") || ct.contains("text") { return "text/html"; }
    "application/octet-stream"
}

fn is_riff_wave(data: &[u8]) -> bool {
    data.len() >= 12
        && (&data[..4] == b"RIFF" || &data[..4] == b"RIFX")
        && &data[8..12] == b"WAVE"
}

/// MIME detection for media that needs the ffmpeg fallback.
pub fn sniff_media(content_type: &str, data: &[u8]) -> &'static str {
    let kind = sniff(content_type, data);
    if kind != "application/octet-stream" { return kind; }
    // A declared media type still selects the decoder when the payload is broken.
    let declared = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if declared.starts_with("video/") {
        return if declared.contains("webm") || declared.contains("matroska") { "video/webm" } else { "video/mp4" };
    }
    if declared.starts_with("audio/") {
        return if declared.contains("ogg") { "audio/ogg" } else { "audio/mpeg" };
    }
    if data.len() > 12 && &data[4..8] == b"ftyp" { return "video/mp4"; }
    if data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) { return "video/webm"; }
    if is_mp3_signature(data) { return "audio/mpeg"; }
    if data.starts_with(b"OggS") { return "audio/ogg"; }
    kind
}

fn is_mp3_signature(data: &[u8]) -> bool {
    if data.starts_with(b"ID3") { return true; }
    Mp3Frames::new(data).next().is_some()
}

pub fn decode(content_type: &str, data: &[u8]) -> Result<Media, CodecError> {
    dispatch(content_type, data, None)
}

/// Same as [`decode`], but a decoded poster image is used when video fails.
pub fn decode_with_poster(content_type: &str, data: &[u8], poster: Option<&[u8]>) -> Result<Media, CodecError> {
    dispatch(content_type, data, poster)
}

fn dispatch(content_type: &str, data: &[u8], poster: Option<&[u8]>) -> Result<Media, CodecError> {
    match sniff_media(content_type, data) {
        "image/png" | "image/bmp" | "image/jpeg" | "image/gif" | "image/webp" =>
            Ok(Media::Image(decode_image(data).map_err(|e| CodecError::Decode(e.to_string()))?)),
        "audio/wav" => Ok(Media::Audio(decode_wav(data)?)),
        other if other.starts_with("audio/") => Ok(Media::Audio(decode_audio_ffmpeg(data)?)),
        other if other.starts_with("video/") => Ok(Media::Video(decode_video_with_poster(data, poster, 8)?)),
        other => Err(CodecError::Unsupported(other.into())),
    }
}

fn read_capped<R: Read>(mut reader: R, limit: usize) -> Result<(Vec<u8>, bool), CodecError> {
    let mut out = Vec::new();
    let mut buf = [0u8; IO_CHUNK];
    loop {
        let n = reader.read(&mut buf).map_err(|e| CodecError::Decode(e.to_string()))?;
        if n == 0 { return Ok((out, false)); }
        let room = limit.saturating_sub(out.len());
        if n > room {
            out.extend_from_slice(&buf[..room]);
            return Ok((out, true));
        }
        out.extend_from_slice(&buf[..n]);
    }
}

fn read_limited<R: Read>(reader: R, limit: usize) -> Result<Vec<u8>, CodecError> {
    let (out, truncated) = read_capped(reader, limit)?;
    if truncated { return Err(CodecError::Decode("input exceeds size limit".into())); }
    Ok(out)
}

/// Unique scratch file; removed on every exit path.
struct TempPath(PathBuf);
impl TempPath {
    fn new(data: &[u8]) -> Result<Self, CodecError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos()).unwrap_or(0);
        let name = std::env::temp_dir().join(format!(
            "ferrum-codec-{}-{}-{}-{}.bin",
            std::process::id(), nanos, NEXT.fetch_add(1, Ordering::Relaxed), data.len()
        ));
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&name)
            .map_err(|e| CodecError::Decode(e.to_string()))?;
        f.write_all(data).map_err(|e| CodecError::Decode(e.to_string()))?;
        drop(f);
        Ok(Self(name))
    }
}
impl AsRef<Path> for TempPath {
    fn as_ref(&self) -> &Path { &self.0 }
}
impl Drop for TempPath {
    fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
}

struct CommandOut { stdout: Vec<u8>, stderr: String, ok: bool }

/// Drain stdout incrementally so a large decode never blocks on a full pipe.
fn finish_command(mut child: Child, limit: usize) -> Result<CommandOut, CodecError> {
    let err_out = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(stderr) = err_out { let _ = stderr.take(8192).read_to_string(&mut s); }
        s
    });
    let stdout = child.stdout.take().ok_or_else(|| CodecError::Decode("no stdout pipe".into()))?;
    let (bytes, truncated) = read_capped(stdout, limit)?;
    if truncated {
        let _ = child.kill();
        let _ = child.wait();
        let _ = err_thread.join();
        return Err(CodecError::Decode("ffmpeg output exceeds size limit".into()));
    }
    let status = child.wait().map_err(|e| CodecError::Decode(e.to_string()))?;
    let stderr = err_thread.join().unwrap_or_default();
    Ok(CommandOut { stdout: bytes, stderr, ok: status.success() })
}

/// ffmpeg on some rolling distributions is built against a newer libjxl than
/// the one installed. Provide compatibility symlinks in a private temp dir so
/// the fallback decoder works without touching system libraries.
fn ffmpeg_command() -> Command {
    let mut cmd = Command::new("ffmpeg");
    let mut paths: Vec<PathBuf> = std::env::var_os("LD_LIBRARY_PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("ferrum-codec-libs-{}", std::process::id()));
    if std::fs::create_dir_all(&dir).is_ok() {
        for (available, wanted) in [
            ("libjxl.so.0.13", "libjxl.so.0.12"),
            ("libjxl_threads.so.0.13", "libjxl_threads.so.0.12"),
        ] {
            let target = dir.join(wanted);
            if target.exists() || target.symlink_metadata().is_ok() { continue; }
            for base in ["/usr/lib", "/usr/local/lib", "/lib"] {
                let source = Path::new(base).join(available);
                if source.exists() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::symlink;
                        let _ = symlink(&source, &target);
                    }
                    break;
                }
            }
        }
        paths.push(dir);
    }
    if !paths.is_empty() {
        if let Some(joined) = std::env::join_paths(paths).ok() { cmd.env("LD_LIBRARY_PATH", joined); }
    }
    cmd
}

fn ffmpeg_error(context: &str, out: &CommandOut) -> CodecError {
    let detail = out.stderr.trim();
    if detail.is_empty() { CodecError::Decode(context.into()) }
    else { CodecError::Decode(format!("{context}: {}", &detail[..detail.len().min(300)])) }
}

/// Decode audio to 44.1kHz stereo PCM through the system ffmpeg binary.
pub fn decode_audio_ffmpeg(data: &[u8]) -> Result<Audio, CodecError> {
    if data.len() > MAX_INPUT_BYTES { return Err(CodecError::Decode("audio input too large".into())); }
    // Reject fake MP3 payloads before spawning ffmpeg.
    if sniff_media("", data) == "audio/mpeg" && !data.starts_with(b"ID3")
        && Mp3Frames::new(data).next().is_none() {
        return Err(CodecError::Decode("no valid MP3 frames".into()));
    }
    let path = TempPath::new(data)?;
    let child = ffmpeg_command()
        .args(["-nostdin", "-v", "error", "-i"]).arg(path.as_ref())
        .args(["-f", "s16le", "-acodec", "pcm_s16le", "-ac", "2", "-ar", "44100", "pipe:1"])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
        .map_err(|e| CodecError::Decode(format!("ffmpeg unavailable: {e}")))?;
    let out = finish_command(child, MAX_PCM_BYTES)?;
    if !out.ok { return Err(ffmpeg_error("ffmpeg audio failed", &out)); }
    if out.stdout.len() % 2 != 0 { return Err(CodecError::Decode("truncated PCM sample".into())); }
    let samples = out.stdout.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    Ok(Audio { sample_rate: 44100, channels: 2, bits: 16, samples })
}

/// Extract up to `max_frames` frames (one per second) from a video via ffmpeg.
pub fn decode_video_ffmpeg(data: &[u8], max_frames: usize) -> Result<Video, CodecError> {
    if data.len() > MAX_INPUT_BYTES { return Err(CodecError::Decode("video input too large".into())); }
    if max_frames == 0 { return Err(CodecError::Decode("max_frames must be positive".into())); }
    let path = TempPath::new(data)?;
    let mut frames = Vec::new();
    let mut last_error = String::new();
    for i in 0..max_frames {
        let child = ffmpeg_command()
            .args(["-nostdin", "-v", "error", "-ss", &i.to_string(), "-i"]).arg(path.as_ref())
            .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "pipe:1"])
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
            .map_err(|e| CodecError::Decode(format!("ffmpeg unavailable: {e}")))?;
        let out = finish_command(child, MAX_FRAME_BYTES)?;
        if !out.ok || out.stdout.is_empty() {
            last_error = out.stderr.trim().to_string();
            break;
        }
        if let Ok(img) = decode_image(&out.stdout) { frames.push(img); }
    }
    if frames.is_empty() {
        return Err(CodecError::Decode(if last_error.is_empty() {
            "ffmpeg video failed".into()
        } else {
            format!("ffmpeg video failed: {}", &last_error[..last_error.len().min(300)])
        }));
    }
    Ok(Video { width: frames[0].width, height: frames[0].height, frames })
}

/// Build a one-frame video from a poster image, optionally resized.
pub fn poster_frame(poster: &[u8], width: usize, height: usize) -> Result<Video, CodecError> {
    let mut img = decode_image(poster).map_err(|e| CodecError::Decode(format!("bad poster: {e}")))?;
    if img.width == 0 || img.height == 0 { return Err(CodecError::Decode("empty poster".into())); }
    if width > 0 && height > 0 && (width, height) != (img.width, img.height) {
        img = img.resize_nearest(width, height);
    }
    Ok(Video { width: img.width, height: img.height, frames: vec![img] })
}

/// Video decode with an image fallback for broken or undecodable files.
pub fn decode_video_with_poster(data: &[u8], poster: Option<&[u8]>, max_frames: usize) -> Result<Video, CodecError> {
    // Container cover art is decoded natively: no external process needed.
    if let Some(native) = native_poster(data) { return native; }
    if let Some(poster) = mjpeg_poster(data) {
        if let Ok(img) = poster {
            return Ok(Video { width: img.width, height: img.height, frames: vec![img] });
        }
    }
    match decode_video_ffmpeg(data, max_frames) {
        Ok(video) => Ok(video),
        Err(err) => match poster {
            Some(p) => poster_frame(p, 0, 0).map_err(|_| err),
            None => Err(err),
        },
    }
}

/// Copy a reader to a bounded buffer, then decode as video.
pub fn decode_video_stream<R: Read>(reader: R, max_frames: usize) -> Result<Video, CodecError> {
    let data = read_limited(reader, MAX_INPUT_BYTES)?;
    decode_video_ffmpeg(&data, max_frames)
}

/// Streamed video decode with poster fallback.
pub fn decode_video_stream_with_poster<R: Read>(reader: R, poster: Option<&[u8]>, max_frames: usize) -> Result<Video, CodecError> {
    let data = read_limited(reader, MAX_INPUT_BYTES)?;
    decode_video_with_poster(&data, poster, max_frames)
}

/// Feed a reader straight into ffmpeg's stdin; no full input buffer is kept.
pub fn decode_audio_pipe<R: Read + Send + 'static>(mut reader: R) -> Result<Audio, CodecError> {
    let mut child = ffmpeg_command()
        .args(["-v", "error", "-i", "pipe:0", "-f", "s16le", "-acodec", "pcm_s16le",
               "-ac", "2", "-ar", "44100", "pipe:1"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
        .map_err(|e| CodecError::Decode(format!("ffmpeg unavailable: {e}")))?;
    let mut stdin = child.stdin.take().ok_or_else(|| CodecError::Decode("no stdin pipe".into()))?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = (|| -> Result<(), CodecError> {
            let mut buf = [0u8; IO_CHUNK];
            let mut total = 0usize;
            loop {
                let n = reader.read(&mut buf).map_err(|e| CodecError::Decode(e.to_string()))?;
                if n == 0 { break; }
                total = total.saturating_add(n);
                if total > MAX_INPUT_BYTES { return Err(CodecError::Decode("input exceeds size limit".into())); }
                stdin.write_all(&buf[..n]).map_err(|e| CodecError::Decode(e.to_string()))?;
            }
            Ok(())
        })();
        let _ = tx.send(result);
    });
    let out = finish_command(child, MAX_PCM_BYTES)?;
    match rx.recv() {
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(CodecError::Decode("ffmpeg input writer died".into())),
        _ => {}
    }
    if !out.ok { return Err(ffmpeg_error("ffmpeg audio failed", &out)); }
    if out.stdout.len() % 2 != 0 { return Err(CodecError::Decode("truncated PCM sample".into())); }
    let samples = out.stdout.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    Ok(Audio { sample_rate: 44100, channels: 2, bits: 16, samples })
}

/// Read any audio container from a stream; WAV is parsed natively,
/// everything else is handed to ffmpeg through a pipe.
pub fn decode_audio_stream<R: Read + Send + 'static>(reader: R) -> Result<Audio, CodecError> {
    let mut reader = reader;
    let mut head = [0u8; 12];
    let mut filled = 0usize;
    while filled < head.len() {
        let n = reader.read(&mut head[filled..]).map_err(|e| CodecError::Decode(e.to_string()))?;
        if n == 0 { break; }
        filled += n;
    }
    if is_riff_wave(&head[..filled]) {
        let rest = read_limited(reader, MAX_WAV_BYTES)?;
        let mut bytes = head[..filled].to_vec();
        bytes.extend_from_slice(&rest);
        return decode_wav(&bytes);
    }
    let rest = read_limited(reader, MAX_INPUT_BYTES)?;
    let mut bytes = head[..filled].to_vec();
    bytes.extend_from_slice(&rest);
    decode_audio_ffmpeg(&bytes)
}

#[derive(Clone, Copy)]
struct Fmt { format: u16, channels: u16, rate: u32, bits: u16 }

#[derive(Clone, Copy, PartialEq, Eq)]
enum WavState { Header, ChunkHeader, Body { id: [u8; 4], remaining: u64, odd: bool }, SkipPad }

/// Incremental RIFF/WAVE parser. `push` accepts arbitrary chunk boundaries,
/// including headers split across network packets.
pub struct WavStream {
    header: [u8; 12],
    header_len: usize,
    chunk_header: [u8; 8],
    chunk_header_len: usize,
    state: WavState,
    big_endian: bool,
    fmt_buf: Vec<u8>,
    pcm: Vec<u8>,
}

impl Default for WavStream {
    fn default() -> Self { Self::new() }
}

impl WavStream {
    pub fn new() -> Self {
        Self {
            header: [0; 12], header_len: 0, chunk_header: [0; 8], chunk_header_len: 0,
            state: WavState::Header, big_endian: false, fmt_buf: Vec::new(), pcm: Vec::new(),
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<(), CodecError> {
        let mut pos = 0;
        while pos < chunk.len() {
            match self.state {
                WavState::Header => {
                    let need = 12 - self.header_len;
                    let n = need.min(chunk.len() - pos);
                    self.header[self.header_len..self.header_len + n].copy_from_slice(&chunk[pos..pos + n]);
                    self.header_len += n;
                    pos += n;
                    if self.header_len == 12 {
                        if &self.header[..4] == b"RIFX" { self.big_endian = true; }
                        if !is_riff_wave(&self.header) {
                            return Err(CodecError::Decode("bad WAV header".into()));
                        }
                        self.state = WavState::ChunkHeader;
                    }
                }
                WavState::ChunkHeader => {
                    let need = 8 - self.chunk_header_len;
                    let n = need.min(chunk.len() - pos);
                    self.chunk_header[self.chunk_header_len..self.chunk_header_len + n]
                        .copy_from_slice(&chunk[pos..pos + n]);
                    self.chunk_header_len += n;
                    pos += n;
                    if self.chunk_header_len == 8 {
                        let mut id = [0u8; 4];
                        id.copy_from_slice(&self.chunk_header[..4]);
                        let len = if self.big_endian {
                            u32::from_be_bytes(self.chunk_header[4..8].try_into().unwrap()) as u64
                        } else {
                            u32::from_le_bytes(self.chunk_header[4..8].try_into().unwrap()) as u64
                        };
                        self.chunk_header_len = 0;
                        self.state = WavState::Body { id, remaining: len, odd: len & 1 == 1 };
                    }
                }
                WavState::Body { id, remaining, odd } => {
                    if remaining == 0 {
                        self.state = if odd { WavState::SkipPad } else { WavState::ChunkHeader };
                        continue;
                    }
                    let n = remaining.min((chunk.len() - pos) as u64) as usize;
                    let body = &chunk[pos..pos + n];
                    pos += n;
                    if &id == b"fmt " {
                        if self.fmt_buf.len() < 64 { self.fmt_buf.extend_from_slice(body); }
                    } else if &id == b"data" {
                        if self.pcm.len().saturating_add(body.len()) > MAX_WAV_BYTES {
                            return Err(CodecError::Decode("WAV data exceeds size limit".into()));
                        }
                        self.pcm.extend_from_slice(body);
                    }
                    self.state = WavState::Body { id, remaining: remaining - n as u64, odd };
                }
                WavState::SkipPad => {
                    pos += 1;
                    self.state = WavState::ChunkHeader;
                }
            }
        }
        Ok(())
    }

    /// Finish the stream; a truncated final chunk yields the samples decoded so far.
    pub fn finish(self) -> Result<Audio, CodecError> {
        if self.header_len != 12 { return Err(CodecError::Decode("truncated WAV header".into())); }
        let fmt = parse_fmt(&self.fmt_buf, self.big_endian)?;
        let samples = decode_pcm(&self.pcm, fmt, self.big_endian)?;
        Ok(Audio { sample_rate: fmt.rate, channels: fmt.channels, bits: 16, samples })
    }
}

fn parse_fmt(buf: &[u8], big_endian: bool) -> Result<Fmt, CodecError> {
    if buf.len() < 16 { return Err(CodecError::Decode("no fmt chunk".into())); }
    let u16at = |at: usize| -> u16 {
        let b: [u8; 2] = buf[at..at + 2].try_into().unwrap();
        if big_endian { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) }
    };
    let u32at = |at: usize| -> u32 {
        let b: [u8; 4] = buf[at..at + 4].try_into().unwrap();
        if big_endian { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
    };
    let mut format = u16at(0);
    let channels = u16at(2);
    let rate = u32at(4);
    let bits = u16at(14);
    if format == 0xfffe && buf.len() >= 40 { format = u16at(24); } // WAVE_FORMAT_EXTENSIBLE
    if !(8000..=384_000).contains(&rate) { return Err(CodecError::Decode("bad WAV sample rate".into())); }
    if !(1..=32).contains(&channels) { return Err(CodecError::Decode("bad WAV channel count".into())); }
    let valid = matches!((format, bits), (1, 8 | 16 | 24 | 32) | (3, 32 | 64));
    if !valid { return Err(CodecError::Decode("unsupported WAV sample format".into())); }
    Ok(Fmt { format, channels, rate, bits })
}

fn decode_pcm(data: &[u8], fmt: Fmt, big_endian: bool) -> Result<Vec<i16>, CodecError> {
    let bytes = (fmt.bits / 8) as usize;
    if bytes == 0 || data.len() / bytes > MAX_SAMPLES {
        return Err(CodecError::Decode("too many WAV samples".into()));
    }
    let mut out = Vec::with_capacity(data.len() / bytes);
    let u32at = |b: &[u8]| -> u32 {
        let a: [u8; 4] = std::array::from_fn(|i| b.get(i).copied().unwrap_or(0));
        if big_endian { u32::from_be_bytes(a) } else { u32::from_le_bytes(a) }
    };
    for chunk in data.chunks_exact(bytes) {
        let s = if fmt.format == 3 {
            let raw = u32at(chunk);
            let bits = if fmt.bits == 32 { raw as u64 } else {
                let second = u32at(&chunk[4..]) as u64;
                if big_endian { ((raw as u64) << 32) | second } else { (second << 32) | raw as u64 }
            };
            let f = if fmt.bits == 32 {
                f32::from_bits(raw as u32).clamp(-1.0, 1.0) as f64
            } else {
                f64::from_bits(bits).clamp(-1.0, 1.0)
            };
            (f * 32767.0) as i16
        } else {
            match fmt.bits {
                8 => ((chunk[0] as i32 - 128) * 256).clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                16 => {
                    let v: [u8; 2] = [chunk[0], chunk[1]];
                    if big_endian { i16::from_be_bytes(v) } else { i16::from_le_bytes(v) }
                }
                24 => {
                    let raw = u32at(chunk);
                    let v = (if big_endian { (raw >> 8) & 0x00ff_ffff } else { raw & 0x00ff_ffff }) as i32;
                    let signed = if v & 0x0080_0000 != 0 { v | !0x00ff_ffff } else { v };
                    (signed >> 8) as i16
                }
                32 => {
                    let v = u32at(chunk) as i32;
                    if big_endian { (v >> 16) as i16 } else { (v >> 16) as i16 }
                }
                _ => unreachable!(),
            }
        };
        out.push(s);
    }
    Ok(out)
}

pub fn decode_wav(data: &[u8]) -> Result<Audio, CodecError> {
    let mut stream = WavStream::new();
    stream.push(data)?;
    stream.finish()
}

/// Parse a WAV file through the incremental reader (bounded memory).
pub fn decode_wav_stream<R: Read>(reader: R) -> Result<Audio, CodecError> {
    let mut reader = reader;
    let mut stream = WavStream::new();
    let mut buf = [0u8; IO_CHUNK];
    let mut total = 0usize;
    loop {
        let n = reader.read(&mut buf).map_err(|e| CodecError::Decode(e.to_string()))?;
        if n == 0 { break; }
        total = total.saturating_add(n);
        if total > MAX_WAV_BYTES { return Err(CodecError::Decode("WAV input too large".into())); }
        stream.push(&buf[..n])?;
    }
    stream.finish()
}

/// One MP3 frame header and its byte range inside the input.
#[derive(Clone, Copy, Debug)]
pub struct Mp3Frame<'a> {
    pub offset: usize,
    pub len: usize,
    pub sample_rate: u32,
    pub channels: u16,
    pub bitrate_kbps: u16,
    pub samples_per_frame: usize,
    pub mpeg1: bool,
    pub data: &'a [u8],
}

const MPEG1_BITRATES: [u16; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
const MPEG2_BITRATES: [u16; 16] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];
const SAMPLE_RATES: [u32; 3] = [44100, 48000, 32000];

/// Scan for valid MPEG Layer III frames, skipping ID3 tags and junk.
pub struct Mp3Frames<'a> { data: &'a [u8], pos: usize }
impl<'a> Mp3Frames<'a> {
    pub fn new(data: &'a [u8]) -> Self { Self { data, pos: 0 } }
}

impl<'a> Iterator for Mp3Frames<'a> {
    type Item = Mp3Frame<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        while self.pos + 4 <= self.data.len() {
            if self.data.starts_with(b"ID3") && self.pos == 0 {
                if self.data.len() < 10 { return None; }
                let size = self.data[6..10].iter().fold(0usize, |acc, b| (acc << 7) | (b & 0x7f) as usize);
                let extra = if self.data[5] & 0x10 != 0 { 10 } else { 0 };
                self.pos = 10usize.saturating_add(size).saturating_add(extra).min(self.data.len());
                continue;
            }
            let h = &self.data[self.pos..self.pos + 4];
            if h[0] != 0xff || h[1] & 0xe0 != 0xe0 { self.pos += 1; continue; }
            let version_bits = (h[1] >> 3) & 0x03;
            let layer_bits = (h[1] >> 1) & 0x03;
            let mpeg1 = version_bits == 3;
            if version_bits == 1 || layer_bits != 1 { self.pos += 1; continue; }
            let rate_idx = (h[2] >> 2) & 0x03;
            if rate_idx == 3 { self.pos += 1; continue; }
            let bit_idx = (h[2] >> 4) & 0x0f;
            let bitrate = if mpeg1 { MPEG1_BITRATES[bit_idx as usize] } else { MPEG2_BITRATES[bit_idx as usize] };
            if bitrate == 0 { self.pos += 1; continue; }
            let rate = SAMPLE_RATES[rate_idx as usize] >> if mpeg1 { 0 } else if version_bits == 2 { 1 } else { 2 };
            let channels = if (h[3] >> 6) == 3 { 1 } else { 2 };
            let samples = if mpeg1 { 1152 } else { 576 };
            let len = ((if mpeg1 { 144_000 } else { 72_000 }) * bitrate as usize / rate as usize)
                + ((h[2] >> 1) & 1) as usize;
            if len < 4 || self.pos + len > self.data.len() { self.pos += 1; continue; }
            let frame = Mp3Frame {
                offset: self.pos, len, sample_rate: rate, channels, bitrate_kbps: bitrate,
                samples_per_frame: samples, mpeg1, data: &self.data[self.pos..self.pos + len],
            };
            self.pos += len;
            return Some(frame);
        }
        None
    }
}

/// Sample rate and channel count from the first valid MP3 frame.
pub fn mp3_info(data: &[u8]) -> Option<(u32, u16)> {
    Mp3Frames::new(data).next().map(|f| (f.sample_rate, f.channels))
}

impl Audio {
    /// Serialize to a valid 16-bit PCM WAV buffer.
    pub fn to_wav(&self) -> Vec<u8> {
        let data_len = self.samples.len() * 2;
        let mut out = Vec::with_capacity(44 + data_len);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36u32 + data_len as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&self.channels.to_le_bytes());
        out.extend_from_slice(&self.sample_rate.to_le_bytes());
        let byte_rate = self.sample_rate as u32 * self.channels as u32 * 2;
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&(self.channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data_len as u32).to_le_bytes());
        for s in &self.samples { out.extend_from_slice(&s.to_le_bytes()); }
        out
    }
}

/// Mix samples down to mono for a simple PCM player.
pub fn to_mono(audio: &Audio) -> Vec<i16> {
    if audio.channels <= 1 { return audio.samples.clone(); }
    let n = audio.channels as usize;
    audio.samples.chunks(n).map(|c| (c.iter().map(|v| *v as i32).sum::<i32>() / n as i32) as i16).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wav_roundtrip() {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x40\x1f\x00\x00\x80\x3e\x00\x00\x02\x00\x10\x00data\x04\x00\x00\x00\x01\x00\xff\xff");
        let a = decode_wav(&wav).unwrap();
        assert_eq!(a.sample_rate, 8000);
        assert_eq!(a.samples, vec![1, -1]);
    }
    #[test]
    fn sniffing() {
        assert_eq!(sniff("", b"\x89PNG\r\n\x1a\nxxxx"), "image/png");
        assert_eq!(sniff("text/html; charset=utf-8", b""), "text/html");
    }
}
