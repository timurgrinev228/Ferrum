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
    match sniff(content_type, data) {
        "image/png" | "image/bmp" => Ok(Media::Image(decode_image(data).map_err(|e| CodecError::Decode(e.to_string()))?)),
        "audio/wav" => Ok(Media::Audio(decode_wav(data)?)),
        other => Err(CodecError::Unsupported(other.into())),
    }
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
