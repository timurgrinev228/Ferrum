//! Codec dispatch: images (PNG/BMP) and audio (PCM WAV), written from scratch.

use ferrum_image::{Image, decode as decode_image};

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
    if ct.contains("wav") || (data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WAVE") { return "audio/wav"; }
    if ct.contains("html") || ct.contains("text") { return "text/html"; }
    "application/octet-stream"
}

pub fn decode(content_type: &str, data: &[u8]) -> Result<Media, CodecError> {
    match sniff_media(content_type, data) {
        "image/png" | "image/bmp" | "image/jpeg" | "image/gif" | "image/webp" =>
            Ok(Media::Image(decode_image(data).map_err(|e| CodecError::Decode(e.to_string()))?)),
        "audio/wav" => Ok(Media::Audio(decode_wav(data)?)),
        other if other.starts_with("audio/") => Ok(Media::Audio(decode_audio_ffmpeg(data)?)),
        other if other.starts_with("video/") => Ok(Media::Video(decode_video_ffmpeg(data, 8)?)),
        other => Err(CodecError::Unsupported(other.into())),
    }
}

/// MIME detection for media that needs the ffmpeg fallback.
pub fn sniff_media(content_type: &str, data: &[u8]) -> &'static str {
    let kind = sniff(content_type, data);
    if kind != "application/octet-stream" { return kind; }
    if data.len() > 12 && &data[4..8] == b"ftyp" { return "video/mp4"; }
    if data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) { return "video/webm"; }
    if data.starts_with(&[0xff, 0xfb]) || data.starts_with(b"ID3") { return "audio/mpeg"; }
    if data.starts_with(b"OggS") { return "audio/ogg"; }
    kind
}

fn temp_file(data: &[u8]) -> Result<std::path::PathBuf, CodecError> {
    use std::io::Write;
    let name = std::env::temp_dir().join(format!("ferrum-codec-{}-{}.bin", std::process::id(), data.len()));
    let mut f = std::fs::File::create(&name).map_err(|e| CodecError::Decode(e.to_string()))?;
    f.write_all(data).map_err(|e| CodecError::Decode(e.to_string()))?;
    Ok(name)
}

/// Decode audio to 44.1kHz stereo PCM through the system ffmpeg binary.
pub fn decode_audio_ffmpeg(data: &[u8]) -> Result<Audio, CodecError> {
    use std::process::Command;
    let path = temp_file(data)?;
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"]).arg(&path)
        .args(["-f", "s16le", "-acodec", "pcm_s16le", "-ac", "2", "-ar", "44100", "pipe:1"])
        .output().map_err(|e| CodecError::Decode(e.to_string()))?;
    let _ = std::fs::remove_file(&path);
    if !out.status.success() { return Err(CodecError::Decode("ffmpeg audio failed".into())); }
    let samples = out.stdout.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    Ok(Audio { sample_rate: 44100, channels: 2, bits: 16, samples })
}

/// Extract up to `max_frames` frames (one per second) from a video via ffmpeg.
pub fn decode_video_ffmpeg(data: &[u8], max_frames: usize) -> Result<Video, CodecError> {
    use std::process::Command;
    let path = temp_file(data)?;
    let mut frames = Vec::new();
    for i in 0..max_frames {
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-ss", &i.to_string(), "-i"]).arg(&path)
            .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "pipe:1"])
            .output().map_err(|e| CodecError::Decode(e.to_string()))?;
        if !out.status.success() || out.stdout.is_empty() { break; }
        if let Ok(img) = ferrum_image::decode(&out.stdout) {
            frames.push(img);
        }
    }
    let _ = std::fs::remove_file(&path);
    if frames.is_empty() { return Err(CodecError::Decode("ffmpeg video failed".into())); }
    Ok(Video { width: frames[0].width, height: frames[0].height, frames })
}

pub fn decode_wav(data: &[u8]) -> Result<Audio, CodecError> {
    if data.len() < 44 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(CodecError::Decode("bad WAV header".into()));
    }
    let mut pos = 12;
    let mut sample_rate = 0u32;
    let mut channels = 0u16;
    let mut bits = 0u16;
    let mut pcm = Vec::new();
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let len = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = &data[pos + 8..(pos + 8 + len).min(data.len())];
        if id == b"fmt " && body.len() >= 16 {
            channels = u16::from_le_bytes(body[2..4].try_into().unwrap());
            sample_rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            bits = u16::from_le_bytes(body[14..16].try_into().unwrap());
        } else if id == b"data" && bits == 16 {
            for v in body.chunks_exact(2) {
                pcm.push(i16::from_le_bytes([v[0], v[1]]));
            }
        }
        pos += 8 + len + (len & 1);
    }
    if sample_rate == 0 || channels == 0 { return Err(CodecError::Decode("no fmt chunk".into())); }
    Ok(Audio { sample_rate, channels, bits, samples: pcm })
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
