//! WebVTT parsing and timed plain-text captions.
use amper_client_core::Error;

#[derive(Debug, PartialEq)]
/// A plain-text WebVTT caption with a half-open playback interval.
pub struct Cue {
    /// Optional identifier supplied above the WebVTT timing line.
    pub id: Option<String>,
    /// Inclusive start time in seconds from the start of the clip.
    pub start: f64,
    /// Exclusive end time in seconds from the start of the clip.
    pub end: f64,
    /// Caption contents for display, with inline tags removed.
    pub text: String,
}
fn time(s: &str) -> Result<f64, Error> {
    let (whole, ms) = s.split_once('.').ok_or("missing milliseconds")?;
    let mut parts = whole.rsplit(':');
    let number = |s: &str, len: usize| -> Result<u64, Error> {
        if s.len() != len || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid timestamp".into());
        }
        Ok(s.parse()?)
    };
    let sec = number(parts.next().unwrap(), 2)?;
    let min = number(parts.next().ok_or("missing minutes")?, 2)?;
    let hours = parts.next().unwrap_or("00");
    if hours.len() < 2 || parts.next().is_some() || sec >= 60 || min >= 60 {
        return Err("invalid WebVTT time".into());
    }
    Ok(number(hours, hours.len())? as f64 * 3600.
        + (min * 60 + sec) as f64
        + number(ms, 3)? as f64 / 1000.)
}
/// WebVTT plain captions. Ignore regions, positioning, styles and inline tags.
pub fn webvtt(input: &str) -> Result<Vec<Cue>, Error> {
    let normalized = input
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let lines: Vec<_> = normalized.lines().collect();
    let mut blocks = lines
        .split(|s| s.trim().is_empty())
        .filter(|b| !b.is_empty());
    let header = blocks.next().ok_or("missing WEBVTT header")?;
    if header[0].split_whitespace().next() != Some("WEBVTT")
        || header.iter().any(|line| line.contains("-->"))
    {
        return Err("missing WEBVTT header".into());
    }
    let mut cues = Vec::new();
    for block in blocks {
        if matches!(
            block[0].split_whitespace().next(),
            Some("NOTE" | "STYLE" | "REGION")
        ) {
            continue;
        }
        let offset = usize::from(!block[0].contains("-->"));
        let (a, b) = block
            .get(offset)
            .and_then(|l| l.split_once("-->"))
            .ok_or("missing cue times")?;
        let start = time(a.trim())?;
        let end = time(b.split_whitespace().next().ok_or("missing cue end")?)?;
        if end <= start {
            return Err("empty cue interval".into());
        }
        let mut text = String::new();
        let mut tag = false;
        for c in block[offset + 1..].join("\n").chars() {
            match c {
                '<' => tag = true,
                '>' if tag => tag = false,
                _ if !tag => text.push(c),
                _ => {}
            }
        }
        let text = text
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&nbsp;", "\u{a0}")
            .replace("&lrm;", "\u{200e}")
            .replace("&rlm;", "\u{200f}")
            .replace("&amp;", "&");
        cues.push(Cue {
            id: (offset == 1).then(|| block[0].to_owned()),
            start,
            end,
            text,
        });
    }
    cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(cues)
}

/// The latest end among each cue and those before it, for [`active`].
pub(crate) fn latest_ends(cues: &[Cue]) -> Vec<f64> {
    cues.iter()
        .scan(0., |latest: &mut f64, cue| {
            if cue.end > *latest {
                *latest = cue.end;
            }
            Some(*latest)
        })
        .collect()
}

/// The cues shown at `position`, in time order. It starts at the first cue that can still be showing, so
/// the cost does not grow with the length of the film.
pub(crate) fn active<'a>(
    cues: &'a [Cue],
    ends: &[f64],
    position: f64,
) -> impl Iterator<Item = &'a Cue> {
    let last = cues.partition_point(|c| c.start <= position);
    let first = ends[..last].partition_point(|&end| end <= position);
    cues[first..last].iter().filter(move |c| position < c.end)
}

#[test]
fn active_cues_skip_the_finished_part_of_a_long_track() {
    use std::fmt::Write;
    let mut track = String::from("WEBVTT\n\n00:00:00.000 --> 00:00:30.000\nlong\n");
    for i in 0..3000 {
        let stamp = |s: u32| format!("{:02}:{:02}:{:02}.000", s / 3600, s / 60 % 60, s % 60);
        write!(track, "\n{} --> {}\n{i}\n", stamp(i * 2), stamp(i * 2 + 3)).unwrap();
    }
    let cues = webvtt(&track).unwrap();
    let ends = latest_ends(&cues);
    for tick in 0..2_410 {
        let position = f64::from(tick) * 2.5;
        let found: Vec<_> = active(&cues, &ends, position).map(|c| &c.text).collect();
        let expected: Vec<_> = cues
            .iter()
            .filter(|c| c.start <= position && position < c.end)
            .map(|c| &c.text)
            .collect();
        assert_eq!(found, expected, "{position}");
    }
    // Two hours in, only the current cues are looked at.
    let position = 5000.5;
    assert!(ends.partition_point(|&end| end <= position) >= 2499);
}
