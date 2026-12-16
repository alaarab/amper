use kira::sound::static_sound::StaticSoundData;
use std::{
    io::{self, Cursor, Error},
    num::NonZeroU32,
};
use vorbis_rs::{VorbisBitrateManagementStrategy, VorbisEncoderBuilder};

pub(super) fn compress(
    input: Vec<u8>,
    target_bitrate: NonZeroU32,
    music: bool,
) -> io::Result<Vec<u8>> {
    let sound = StaticSoundData::from_cursor(Cursor::new(input.clone())).map_err(Error::other)?;
    let rate = sound.sample_rate;
    let frames = &sound.frames;
    if frames.is_empty() || rate == 0 {
        return Err(Error::other("empty audio clip"));
    }
    if music
        && input.len() as u128 * 8 * u128::from(rate)
            <= frames.len() as u128 * u128::from(target_bitrate.get())
    {
        return Ok(input);
    }
    let mono = frames.iter().all(|f| f.left == f.right);
    let channels = if mono { 1u8 } else { 2 };
    let mut encoder = VorbisEncoderBuilder::new_with_serial(
        rate.try_into().map_err(Error::other)?,
        channels.try_into().map_err(Error::other)?,
        Vec::new(),
        1,
    )
    .bitrate_management_strategy(VorbisBitrateManagementStrategy::Vbr { target_bitrate })
    .build()
    .map_err(Error::other)?;
    for chunk in frames.chunks(4096) {
        let mut block = vec![chunk.iter().map(|f| f.left).collect::<Vec<_>>()];
        if !mono {
            block.push(chunk.iter().map(|f| f.right).collect())
        }
        encoder.encode_audio_block(block).map_err(Error::other)?;
    }
    let output = encoder.finish().map_err(Error::other)?;
    if output.len() >= input.len() {
        return Ok(input);
    }
    let decoded =
        StaticSoundData::from_cursor(Cursor::new(output.clone())).map_err(Error::other)?;
    if decoded.sample_rate != rate || decoded.frames.is_empty() {
        return Err(Error::other("invalid Vorbis round trip"));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wav_to_vorbis() {
        let mut wav = b"RIFF".to_vec();
        wav.extend(96036u32.to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend(48000u32.to_le_bytes());
        wav.extend(96000u32.to_le_bytes());
        wav.extend(b"\x02\0\x10\0data");
        wav.extend(96000u32.to_le_bytes());
        for i in 0..48000 {
            wav.extend(((amper_core::det::sin(i as f32 * 0.06) * 8192.) as i16).to_le_bytes())
        }
        let out = compress(wav, 64000.try_into().unwrap(), false).unwrap();
        assert!(out.starts_with(b"OggS"));
        use amper_audio::{Audio, Emit, PlayParams};
        let mut mixer = Audio::null(1, 1);
        let bank = amper_client_core::DataPath::from_bytes(
            "bank.json",
            br#"{"test":{"files":["tone.wav"],"bus":"ui"}}"#.as_slice(),
            0,
        );
        mixer
            .load_bank_with(&bank, |_| Ok(out.clone().into()))
            .unwrap();
        let cue = mixer.sound("test").unwrap();
        assert!(mixer.play(cue, Emit::Ui, &PlayParams::default()).is_some());
        let sound = StaticSoundData::from_cursor(Cursor::new(out)).unwrap();
        assert!(sound.frames.iter().any(|f| f.left.abs() > 0.1));
    }
}
