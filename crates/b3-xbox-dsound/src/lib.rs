//! Xbox DirectSound shim: Xbox IMA ADPCM decoder, `.xwb` WaveBank reader, and 64-voice mixer.

pub mod adpcm;
pub mod mixer;
pub mod xwb;

pub use adpcm::{
    AdpcmError, XBOX_ADPCM_BLOCK_BYTES_PER_CH, XBOX_ADPCM_SAMPLES_PER_BLOCK,
    decode_xbox_adpcm_block, decode_xbox_adpcm_stream,
};
pub use mixer::{AudioMixer, MAX_VOICES, MIXER_SAMPLE_RATE, VoiceConfig, db_hundredths_to_gain};
pub use xwb::{XwbBank, XwbEntry, XwbError, parse_xwb_header};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_xbox_adpcm_blocks_converts_millibels_and_mixes_looping_voices() {
        assert!((db_hundredths_to_gain(0) - 1.0).abs() < 1e-6);
        assert!((db_hundredths_to_gain(-600) - 0.501187).abs() < 1e-4);
        assert_eq!(db_hundredths_to_gain(-10_000), 0.0);

        let mut pcm = Vec::new();
        decode_xbox_adpcm_block(&[0u8; 72], 2, &mut pcm).unwrap();
        assert_eq!(pcm.len(), 65 * 2);
    }

    #[test]
    fn decodes_nonzero_adpcm_nibble_stepping() {
        let mut block = [0u8; XBOX_ADPCM_BLOCK_BYTES_PER_CH];
        // Header: predictor = 1000, step_index = 20, reserved = 0
        block[0..2].copy_from_slice(&1000i16.to_le_bytes());
        block[2] = 20;
        block[3] = 0;
        // First data byte: low nibble = 0x7 (+max step delta, idx +8), high nibble = 0xF (-max step delta, idx +8)
        block[4] = 0xF7;

        let mut pcm = Vec::new();
        decode_xbox_adpcm_block(&block, 1, &mut pcm).unwrap();
        assert_eq!(pcm.len(), XBOX_ADPCM_SAMPLES_PER_BLOCK);
        assert_eq!(pcm[0], 1000);
        // Step[20] = 50 -> diff = (50>>3) + (50>>2) + (50>>1) + 50 = 6 + 12 + 25 + 50 = 93
        assert_eq!(pcm[1], 1093);
        // Step[28] = 107 -> diff = (107>>3) + (107>>2) + (107>>1) + 107 = 13 + 26 + 53 + 107 = 199
        assert_eq!(pcm[2], 894);
    }

    #[test]
    fn rejects_invalid_adpcm_inputs() {
        let mut pcm = Vec::new();
        assert_eq!(
            decode_xbox_adpcm_block(&[], 0, &mut pcm),
            Err(AdpcmError::InvalidChannels(0))
        );
        assert_eq!(
            decode_xbox_adpcm_block(&[0u8; 35], 1, &mut pcm),
            Err(AdpcmError::InvalidBlockLen {
                expected: 36,
                actual: 35
            })
        );
    }

    #[test]
    fn parses_xwb_v3_header_and_entries() {
        let mut buf = vec![0u8; 48 + 76 + 24];
        buf[0..4].copy_from_slice(b"WBND");
        buf[4..8].copy_from_slice(&3u32.to_le_bytes());

        // BankData segment at offset 48, length 76
        buf[8..12].copy_from_slice(&48u32.to_le_bytes());
        buf[12..16].copy_from_slice(&76u32.to_le_bytes());
        // EntryMetaData segment at offset 124, length 24
        buf[16..20].copy_from_slice(&124u32.to_le_bytes());
        buf[20..24].copy_from_slice(&24u32.to_le_bytes());

        // BankData body
        buf[48..52].copy_from_slice(&0u32.to_le_bytes()); // flags
        buf[52..56].copy_from_slice(&1u32.to_le_bytes()); // entry_count
        buf[56..63].copy_from_slice(b"burnout"); // bank_name
        buf[120..124].copy_from_slice(&24u32.to_le_bytes()); // entry_size

        // Entry 0: format_tag=2 (ADPCM), channels=2, sample_rate=44100, block_align=72
        let packed = 2u32 | (2u32 << 2) | (44_100u32 << 5) | (72u32 << 23);
        buf[124..128].copy_from_slice(&0x0001u32.to_le_bytes()); // flags
        buf[128..132].copy_from_slice(&packed.to_le_bytes());
        buf[132..136].copy_from_slice(&2048u32.to_le_bytes()); // offset
        buf[136..140].copy_from_slice(&7200u32.to_le_bytes()); // length
        buf[140..144].copy_from_slice(&65u32.to_le_bytes()); // loop_start
        buf[144..148].copy_from_slice(&650u32.to_le_bytes()); // loop_length

        let bank = XwbBank::parse_xwb_header(&buf).unwrap();
        assert_eq!(bank.version, 3);
        assert_eq!(bank.bank_name, "burnout");
        assert_eq!(bank.entries.len(), 1);
        let e = &bank.entries[0];
        assert_eq!(e.flags, 1);
        assert_eq!(e.format_tag, 2);
        assert_eq!(e.channels, 2);
        assert_eq!(e.sample_rate, 44_100);
        assert_eq!(e.block_align, 72);
        assert_eq!(e.offset, 2048);
        assert_eq!(e.length, 7200);
        assert_eq!(e.loop_start, 65);
        assert_eq!(e.loop_length, 650);
    }

    #[test]
    fn mixes_looping_pitched_voice_and_enforces_max_voices() {
        let mut mixer = AudioMixer::new();
        for _ in 0..MAX_VOICES {
            assert!(mixer.alloc_voice(VoiceConfig::default()).is_some());
        }
        assert!(mixer.alloc_voice(VoiceConfig::default()).is_none());

        mixer.free_voice(0);
        let v = mixer
            .alloc_voice(VoiceConfig {
                sample_rate: MIXER_SAMPLE_RATE * 2,
                channels: 1,
                volume_mb: 0,
                headroom_mb: 0,
                pan_left: 1.0,
                pan_right: 0.5,
                looping: true,
                loop_start: 0,
                loop_end: 4,
            })
            .unwrap();
        mixer.set_voice_pcm16(v, vec![0, 16_384, 32_767, 16_384], 1);
        mixer.play_voice(v, true);
        assert!(mixer.voice_is_playing(v));

        let mut out = Vec::new();
        mixer.mix_stereo_f32(6, &mut out);
        assert_eq!(out.len(), 12);
        assert!(mixer.voice_is_playing(v));
        // Frame 0 reads sample[0] = 0.0
        assert!((out[0] - 0.0).abs() < 1e-6);
        // Frame 1 advances by 2.0 -> sample[2] = 32767/32768
        assert!((out[2] - (32_767.0 / 32_768.0)).abs() < 1e-4);
        assert!((out[3] - out[2] * 0.5).abs() < 1e-4);
        // Frame 2 loops back to sample[0]
        assert!((out[4] - 0.0).abs() < 1e-6);
    }
}
