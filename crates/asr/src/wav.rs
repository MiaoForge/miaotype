//! Minimal pure-Rust reader for 16-bit signed PCM WAV files (mono, 16 kHz).

use std::fs;
use std::path::Path;

use crate::AsrError;

/// Parsed mono 16 kHz PCM samples normalized to `[-1.0, 1.0]`.
#[derive(Debug, Clone, PartialEq)]
pub struct WavPcm {
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

/// Read a standard RIFF/WAVE uncompressed 16-bit PCM mono 16 kHz file.
pub fn read_wav_pcm16_mono_16k(path: &Path) -> Result<WavPcm, AsrError> {
    let bytes = fs::read(path).map_err(|err| AsrError::InferenceFailed {
        reason: format!("failed to read WAV file: {err}"),
    })?;
    parse_wav_pcm16_mono_16k(&bytes)
}

/// Parse standard RIFF/WAVE uncompressed 16-bit PCM mono 16 kHz bytes.
pub fn parse_wav_pcm16_mono_16k(bytes: &[u8]) -> Result<WavPcm, AsrError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(AsrError::InferenceFailed {
            reason: "invalid WAV header (expected RIFF/WAVE)".to_owned(),
        });
    }

    let mut offset = 12usize;
    let mut audio_format: Option<u16> = None;
    let mut channels: Option<u16> = None;
    let mut sample_rate: Option<u32> = None;
    let mut bits_per_sample: Option<u16> = None;
    let mut data_slice: Option<&[u8]> = None;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let payload_start = offset + 8;
        let payload_end = payload_start.saturating_add(chunk_size).min(bytes.len());

        if chunk_id == b"fmt " {
            if payload_end - payload_start < 16 {
                return Err(AsrError::InferenceFailed {
                    reason: "WAV fmt chunk too short".to_owned(),
                });
            }
            let fmt = &bytes[payload_start..payload_end];
            audio_format = Some(u16::from_le_bytes([fmt[0], fmt[1]]));
            channels = Some(u16::from_le_bytes([fmt[2], fmt[3]]));
            sample_rate = Some(u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]));
            bits_per_sample = Some(u16::from_le_bytes([fmt[14], fmt[15]]));
        } else if chunk_id == b"data" {
            data_slice = Some(&bytes[payload_start..payload_end]);
        }

        // RIFF chunks are word-aligned (padded to even byte boundary).
        offset = payload_start
            .saturating_add(chunk_size)
            .saturating_add(chunk_size & 1);
    }

    if audio_format != Some(1) {
        return Err(AsrError::InferenceFailed {
            reason: "unsupported WAV format (expected uncompressed PCM = 1)".to_owned(),
        });
    }
    if channels != Some(1) {
        return Err(AsrError::InferenceFailed {
            reason: format!("unsupported WAV channel count {:?} (expected 1)", channels),
        });
    }
    let sr = sample_rate.ok_or_else(|| AsrError::InferenceFailed {
        reason: "WAV missing sample rate".to_owned(),
    })?;
    if bits_per_sample != Some(16) {
        return Err(AsrError::InferenceFailed {
            reason: format!(
                "unsupported WAV bits per sample {:?} (expected 16)",
                bits_per_sample
            ),
        });
    }
    let data = data_slice.ok_or_else(|| AsrError::InferenceFailed {
        reason: "WAV missing data chunk".to_owned(),
    })?;

    let mut samples = Vec::with_capacity(data.len() / 2);
    for &[lo, hi] in data.as_chunks::<2>().0 {
        let s = i16::from_le_bytes([lo, hi]);
        samples.push((s as f32 / 32_768.0).clamp(-1.0, 1.0));
    }

    Ok(WavPcm {
        sample_rate: sr,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_wav(sample_rate: u32, channels: u16, pcm: &[i16]) -> Vec<u8> {
        let data_len = (pcm.len() * 2) as u32;
        let byte_rate = sample_rate * channels as u32 * 2;
        let block_align = channels * 2;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for &s in pcm {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    #[test]
    fn parses_mono_16bit_pcm_wav_and_rejects_stereo() {
        let bytes = build_wav(16_000, 1, &[0, 16_384, -16_384]);
        let wav = parse_wav_pcm16_mono_16k(&bytes).expect("valid mono wav");
        assert_eq!(wav.sample_rate, 16_000);
        assert_eq!(wav.samples.len(), 3);
        assert!((wav.samples[1] - 0.5).abs() < 1e-6);
        assert!((wav.samples[2] + 0.5).abs() < 1e-6);

        let stereo = build_wav(16_000, 2, &[0, 0]);
        assert!(parse_wav_pcm16_mono_16k(&stereo).is_err());
    }
}
