//! Xbox IMA ADPCM block decoder.

use std::fmt;

/// Byte length of one Xbox IMA ADPCM block per audio channel.
pub const XBOX_ADPCM_BLOCK_BYTES_PER_CH: usize = 36;

/// Number of PCM samples (frames per channel) emitted per Xbox IMA ADPCM block.
pub const XBOX_ADPCM_SAMPLES_PER_BLOCK: usize = 65;

/// Standard IMA ADPCM step-size lookup table (89 entries).
const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Standard IMA ADPCM step-index delta table (16 entries).
const IMA_INDEX_TABLE: [i32; 16] = [
    -1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8,
];

/// Errors returned by the Xbox IMA ADPCM decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdpcmError {
    /// Channel count must be at least 1.
    InvalidChannels(usize),
    /// Block byte length did not match `channels * XBOX_ADPCM_BLOCK_BYTES_PER_CH`.
    InvalidBlockLen { expected: usize, actual: usize },
}

impl fmt::Display for AdpcmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChannels(ch) => write!(f, "invalid ADPCM channel count: {ch}"),
            Self::InvalidBlockLen { expected, actual } => {
                write!(
                    f,
                    "invalid ADPCM block length: expected {expected} bytes, got {actual}"
                )
            }
        }
    }
}

impl std::error::Error for AdpcmError {}

#[inline]
fn decode_nibble(nibble: u8, predictor: &mut i32, step_index: &mut i32) -> i16 {
    let step = IMA_STEP_TABLE[*step_index as usize];
    let mut diff = step >> 3;
    if (nibble & 1) != 0 {
        diff += step >> 2;
    }
    if (nibble & 2) != 0 {
        diff += step >> 1;
    }
    if (nibble & 4) != 0 {
        diff += step;
    }
    if (nibble & 8) != 0 {
        *predictor -= diff;
    } else {
        *predictor += diff;
    }
    *predictor = (*predictor).clamp(i16::MIN as i32, i16::MAX as i32);
    *step_index = (*step_index + IMA_INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88);
    *predictor as i16
}

/// Decodes a single Xbox IMA ADPCM block into interleaved 16-bit signed PCM samples.
///
/// Each channel has a 4-byte header (`predictor: i16 LE`, `step_index: u8` clamped to `0..=88`,
/// `reserved: u8`) emitting the initial predictor sample, followed by 8 iterations of 4-byte
/// (8-nibble) words per channel emitting `8 * 8 = 64` additional samples per channel (65 frames
/// total interleaved across `channels`).
pub fn decode_xbox_adpcm_block(
    block: &[u8],
    channels: usize,
    out_interleaved_i16: &mut Vec<i16>,
) -> Result<(), AdpcmError> {
    if channels == 0 {
        return Err(AdpcmError::InvalidChannels(channels));
    }
    let expected = channels
        .checked_mul(XBOX_ADPCM_BLOCK_BYTES_PER_CH)
        .ok_or(AdpcmError::InvalidChannels(channels))?;
    if block.len() != expected {
        return Err(AdpcmError::InvalidBlockLen {
            expected,
            actual: block.len(),
        });
    }

    out_interleaved_i16.reserve(XBOX_ADPCM_SAMPLES_PER_BLOCK * channels);

    let mut predictors = vec![0i32; channels];
    let mut step_indices = vec![0i32; channels];

    // 4-byte header per channel, emitting the initial predictor sample frame.
    for ch in 0..channels {
        let off = ch * 4;
        let pred = i16::from_le_bytes([block[off], block[off + 1]]);
        let idx = (block[off + 2] as i32).clamp(0, 88);
        // block[off + 3] is reserved.
        predictors[ch] = pred as i32;
        step_indices[ch] = idx;
        out_interleaved_i16.push(pred);
    }

    // 8 iterations of 4-byte (8-nibble) words per channel.
    let header_bytes = channels * 4;
    let mut chunk_samples = vec![[0i16; 8]; channels];

    for chunk in 0..8 {
        let chunk_base = header_bytes + chunk * channels * 4;
        for ch in 0..channels {
            let word_off = chunk_base + ch * 4;
            let mut s = 0;
            for b in 0..4 {
                let byte = block[word_off + b];
                chunk_samples[ch][s] =
                    decode_nibble(byte & 0x0F, &mut predictors[ch], &mut step_indices[ch]);
                s += 1;
                chunk_samples[ch][s] =
                    decode_nibble((byte >> 4) & 0x0F, &mut predictors[ch], &mut step_indices[ch]);
                s += 1;
            }
        }
        for s in 0..8 {
            for ch in 0..channels {
                out_interleaved_i16.push(chunk_samples[ch][s]);
            }
        }
    }

    Ok(())
}

/// Decodes a sequence of contiguous Xbox IMA ADPCM blocks into interleaved PCM16 samples.
pub fn decode_xbox_adpcm_stream(data: &[u8], channels: usize) -> Result<Vec<i16>, AdpcmError> {
    if channels == 0 {
        return Err(AdpcmError::InvalidChannels(channels));
    }
    let block_bytes = channels
        .checked_mul(XBOX_ADPCM_BLOCK_BYTES_PER_CH)
        .ok_or(AdpcmError::InvalidChannels(channels))?;
    if !data.len().is_multiple_of(block_bytes) {
        return Err(AdpcmError::InvalidBlockLen {
            expected: ((data.len() / block_bytes) + 1) * block_bytes,
            actual: data.len(),
        });
    }
    let num_blocks = data.len() / block_bytes;
    let mut out = Vec::with_capacity(num_blocks * XBOX_ADPCM_SAMPLES_PER_BLOCK * channels);
    for chunk in data.chunks_exact(block_bytes) {
        decode_xbox_adpcm_block(chunk, channels, &mut out)?;
    }
    Ok(out)
}
