fn sounds(cx: &mut InitCx<'_>) -> Result<(), Error> {
    cx.ui.load_font(&DataPath::from_bytes(
        "station.ttf",
        &include_bytes!("../assets/station.ttf")[..],
        0,
    ))?;
    let bank = DataPath::from_bytes("bank.json", &include_bytes!("../assets/bank.json")[..], 0);
    cx.audio.load_bank_shared(&bank, |file| {
        let bytes: &[u8] = match file.file_name().and_then(|s| s.to_str()) {
            Some("jump.wav") => include_bytes!("../assets/jump.wav"),
            Some("pickup.wav") => include_bytes!("../assets/pickup.wav"),
            Some("footstep.wav") => include_bytes!("../assets/footstep.wav"),
            Some("click.wav") => include_bytes!("../assets/click.wav"),
            _ => return Err("Unknown starter cue".into()),
        };
        Ok(bytes.into())
    })
}
