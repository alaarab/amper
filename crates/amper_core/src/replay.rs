//! Deterministic replays: the seed, the game's configuration bytes and every seat's input for
//! every tick, with state hashes to prove that playback matches the recording.
//!
//! A [`Recorder`] collects one step at a time. [`Recorder::finish`] returns a [`Replay`],
//! which [`Replay::write`] and [`Replay::read`] store as bytes. A [`Player`] rebuilds the
//! world with [`Rules::new`] from a configuration the game decodes from
//! [`Header::config`], steps it as fast as the CPU allows, checks every recorded hash and
//! reports the first tick whose hash differs.
//!
//! Inputs are stored as their [`Wire`] encoding. A tick on which no seat changed its input
//! costs nothing: it only extends the run length stored before the next tick that changed.
//!
//! ```
//! use amper_core::{
//!     Hasher64, Rules, Tick,
//!     replay::{Header, Player, Recorder, Replay},
//!     wire::{Bad, BitReader, BitWriter, Full, Wire, WireCx},
//! };
//!
//! #[derive(Clone, Copy, Default, PartialEq)]
//! struct Push(u8);
//! impl Wire for Push {
//!     const SCHEMA: u64 = 1;
//!     fn write(&self, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
//!         w.write_bits(self.0.into(), 8)
//!     }
//!     fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<Self, Bad> {
//!         Ok(Self(r.read_bits(8)? as u8))
//!     }
//! }
//!
//! struct Sum { tick: Tick, total: u64 }
//! impl Rules for Sum {
//!     type Config = u64;
//!     type Input = Push;
//!     type Event = ();
//!     fn new(start: &u64, seed: u64) -> Self { Self { tick: 0, total: start ^ seed } }
//!     fn step(&mut self, inputs: &[Push], _: &mut Vec<()>) {
//!         self.total += inputs.iter().map(|push| u64::from(push.0)).sum::<u64>();
//!         self.tick += 1;
//!     }
//!     fn tick(&self) -> Tick { self.tick }
//!     fn hash(&self) -> u64 { Hasher64::new().u64(self.total).finish() }
//! }
//!
//! let header = Header::new(7, 42, 2, 10u64.to_le_bytes().to_vec());
//! let mut world = Sum::new(&10, 42);
//! let mut recorder = Recorder::<Push>::new(header, 30);
//! for tick in 0..120u8 {
//!     let inputs = [Push(tick / 60), Push(1)];
//!     world.step(&inputs, &mut Vec::new());
//!     recorder.record(&world, &inputs).unwrap();
//! }
//! let bytes = recorder.finish(world.hash()).to_bytes();
//!
//! let replay = Replay::from_bytes(&bytes).unwrap();
//! let start = u64::from_le_bytes(replay.header.config[..8].try_into().unwrap());
//! let mut player = Player::<Sum>::new(&replay, &start).unwrap();
//! assert_eq!(player.play_to_end().unwrap(), 120);
//! assert_eq!(player.world().total, world.total);
//! ```

use crate::{
    Rules, Tick,
    wire::{Bad, BitReader, BitWriter, Full, Wire, WireCx},
};
use core::fmt;
use std::io::{self, Read, Write};

/// The first bytes of every replay.
pub const MAGIC: [u8; 8] = *b"AMPRPLY\0";
/// The format version [`Replay::write`] produces and [`Replay::read`] accepts.
pub const VERSION: u16 = 1;
/// Upper bound on the configuration bytes and the encoded inputs, checked when reading.
const MAX_SECTION: u32 = 1 << 30;

/// What a replay needs before its first tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The game's fingerprint of its rules and protocol. [`Player`] does not interpret it; the
    /// game compares it with its own before playing.
    pub schema: u64,
    /// The seed passed to [`Rules::new`].
    pub seed: u64,
    /// Number of seats: the length of the input slice of every step.
    pub seats: u16,
    /// Field widths the inputs were encoded with.
    pub wire: WireCx,
    /// The game's own encoding of its [`Rules::Config`].
    pub config: Vec<u8>,
}

impl Header {
    /// A header with default wire field widths.
    pub fn new(schema: u64, seed: u64, seats: u16, config: Vec<u8>) -> Self {
        Self {
            schema,
            seed,
            seats,
            wire: WireCx::default(),
            config,
        }
    }
}

/// A complete recording: the header, the encoded inputs and the state hashes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replay {
    /// Seed, seats and game configuration.
    pub header: Header,
    /// [`Wire::SCHEMA`] of the input type the steps were encoded with.
    pub input_schema: u64,
    /// Number of recorded steps.
    pub ticks: Tick,
    /// State hashes after the step that reached each tick, in increasing tick order.
    pub hashes: Vec<(Tick, u64)>,
    /// State hash after the last step.
    pub final_hash: u64,
    steps: Vec<u8>,
}

/// Why a replay could not be read, recorded or played.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayError {
    /// The bytes are not a replay, use another version or are truncated.
    Format(
        /// What was wrong with the bytes.
        &'static str,
    ),
    /// The replay's inputs were encoded from a different input type.
    InputSchema {
        /// [`Wire::SCHEMA`] of the input type the player decodes.
        expected: u64,
        /// The fingerprint stored in the replay.
        found: u64,
    },
    /// A step's inputs did not fit their wire encoding.
    Encode,
    /// The number of inputs passed to [`Recorder::push`] is not the header's seat count.
    Seats {
        /// The header's seat count.
        expected: u16,
        /// The number of inputs given.
        found: usize,
    },
    /// A step arrived for another tick than the one the recording reached.
    Gap {
        /// The recorder's next tick.
        expected: Tick,
        /// The step's tick.
        found: Tick,
    },
    /// Playback produced a different state from the recording.
    Diverged {
        /// The first tick whose recorded hash differs. Earlier ticks without a hash may
        /// already differ: record with a hash every tick to find the exact step.
        tick: Tick,
        /// The recorded hash.
        expected: u64,
        /// The hash the player computed.
        actual: u64,
    },
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format(why) => write!(f, "invalid replay: {why}"),
            Self::InputSchema { expected, found } => write!(
                f,
                "replay inputs use schema {found:016x}, this build reads {expected:016x}"
            ),
            Self::Encode => f.write_str("replay input does not fit its wire encoding"),
            Self::Seats { expected, found } => {
                write!(f, "replay step has {found} inputs for {expected} seats")
            }
            Self::Gap { expected, found } => {
                write!(
                    f,
                    "replay step for tick {found} when tick {expected} was next"
                )
            }
            Self::Diverged {
                tick,
                expected,
                actual,
            } => write!(
                f,
                "replay diverged at tick {tick}: recorded hash {expected:016x}, played {actual:016x}"
            ),
        }
    }
}

impl core::error::Error for ReplayError {}

impl From<ReplayError> for io::Error {
    fn from(error: ReplayError) -> Self {
        io::Error::new(io::ErrorKind::InvalidData, error)
    }
}

/// Collects a match's steps. Call [`Self::record`] (or [`Self::push`]) after every step, in
/// order from tick zero, then [`Self::finish`].
pub struct Recorder<I> {
    header: Header,
    hash_every: Tick,
    ticks: Tick,
    unchanged: u32,
    input: std::marker::PhantomData<I>,
    previous: Vec<EncodedInput>,
    current: Vec<EncodedInput>,
    steps: Vec<u8>,
    scratch: Vec<u8>,
    hashes: Vec<(Tick, u64)>,
}

impl<I: Wire + Copy + Default + PartialEq> Recorder<I> {
    /// Starts an empty recording. [`Self::record`] stores the state hash after every
    /// `hash_every` steps; zero stores only the final hash.
    pub fn new(header: Header, hash_every: Tick) -> Self {
        let seats = usize::from(header.seats);
        let mut scratch = vec![0; 64 * seats.max(1)];
        let mut initial = EncodedInput::default();
        // An unencodable default cannot stand in for any recorded input.
        let previous = if seats > 0
            && initial
                .encode(&I::default(), &header.wire, &mut scratch)
                .is_ok()
        {
            vec![initial; seats]
        } else {
            Vec::new()
        };
        Self {
            header,
            hash_every,
            ticks: 0,
            unchanged: 0,
            input: std::marker::PhantomData,
            previous,
            current: Vec::with_capacity(seats),
            steps: Vec::new(),
            scratch,
            hashes: Vec::new(),
        }
    }

    /// Steps recorded so far, which is also the tick the next step starts from.
    pub fn ticks(&self) -> Tick {
        self.ticks
    }

    /// Whether [`Self::record`] stores a hash after the step that reaches `tick`.
    pub fn hash_due(&self, tick: Tick) -> bool {
        self.hash_every != 0 && tick.is_multiple_of(self.hash_every)
    }

    /// Records a step from the world right after it, adding its hash when one is due.
    ///
    /// # Errors
    ///
    /// Fails if the inputs are not one per seat or do not fit their wire encoding.
    pub fn record<R: Rules<Input = I>>(
        &mut self,
        world: &R,
        inputs: &[I],
    ) -> Result<(), ReplayError> {
        let hash = self.hash_due(self.ticks + 1).then(|| world.hash());
        self.push(inputs, hash)
    }

    /// Records a step's inputs, one per seat, and optionally the state hash after it.
    ///
    /// # Errors
    ///
    /// Fails if the inputs are not one per seat or do not fit their wire encoding.
    pub fn push(&mut self, inputs: &[I], hash: Option<u64>) -> Result<(), ReplayError> {
        if inputs.len() != usize::from(self.header.seats) {
            return Err(ReplayError::Seats {
                expected: self.header.seats,
                found: inputs.len(),
            });
        }
        self.current
            .resize_with(inputs.len(), EncodedInput::default);
        for (encoded, input) in self.current.iter_mut().zip(inputs) {
            encoded.encode(input, &self.header.wire, &mut self.scratch)?;
        }
        if self.current != self.previous {
            let bits = encode_growing(&mut self.scratch, |writer| {
                for (seat, new) in self.current.iter().enumerate() {
                    let changed = self.previous.get(seat) != Some(new);
                    writer.write_bool(changed)?;
                    if changed {
                        // Preserve each codec's original position in the step.
                        inputs[seat].write(writer, &self.header.wire)?;
                    }
                }
                Ok(())
            })?;
            write_leb(&mut self.steps, u64::from(self.unchanged));
            self.steps
                .extend_from_slice(&self.scratch[..bits.div_ceil(8)]);
            self.unchanged = 0;
            std::mem::swap(&mut self.previous, &mut self.current);
        } else {
            self.unchanged += 1;
        }
        self.ticks += 1;
        if let Some(hash) = hash {
            self.hashes.push((self.ticks, hash));
        }
        Ok(())
    }

    /// Completes the recording with the hash of the final state.
    pub fn finish(self, final_hash: u64) -> Replay {
        Replay {
            header: self.header,
            input_schema: I::SCHEMA,
            ticks: self.ticks,
            hashes: self.hashes,
            final_hash,
            steps: self.steps,
        }
    }
}

/// Keep the bit length as well as the bytes: the last byte may be padded.
#[derive(Clone, Default, PartialEq)]
struct EncodedInput {
    bytes: Vec<u8>,
    bits: usize,
}

impl EncodedInput {
    fn encode(
        &mut self,
        input: &impl Wire,
        cx: &WireCx,
        scratch: &mut Vec<u8>,
    ) -> Result<(), ReplayError> {
        self.bits = encode_growing(scratch, |writer| input.write(writer, cx))?;
        self.bytes.clear();
        self.bytes
            .extend_from_slice(&scratch[..self.bits.div_ceil(8)]);
        Ok(())
    }
}

// Share the step's scratch space and growth limit with standalone comparisons.
fn encode_growing(
    buffer: &mut Vec<u8>,
    mut write: impl FnMut(&mut BitWriter<'_>) -> Result<(), Full>,
) -> Result<usize, ReplayError> {
    loop {
        let mut writer = BitWriter::new(buffer);
        if write(&mut writer).is_ok() {
            return Ok(writer.bits());
        }
        if buffer.len() >= 1 << 20 {
            return Err(ReplayError::Encode);
        }
        buffer.resize(buffer.len() * 2, 0);
    }
}

impl Replay {
    /// Encoded size of the per-tick inputs in bytes.
    pub fn input_bytes(&self) -> usize {
        self.steps.len()
    }

    /// Encodes the replay into a byte vector.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.header.config.len() + self.steps.len());
        self.write(&mut out).expect("writing to a vector");
        out
    }

    /// Writes the replay. All integers are little-endian.
    ///
    /// # Errors
    ///
    /// Propagates write failures.
    pub fn write(&self, mut out: impl Write) -> io::Result<()> {
        let h = &self.header;
        out.write_all(&MAGIC)?;
        out.write_all(&VERSION.to_le_bytes())?;
        out.write_all(&h.schema.to_le_bytes())?;
        out.write_all(&self.input_schema.to_le_bytes())?;
        out.write_all(&h.seed.to_le_bytes())?;
        out.write_all(&h.seats.to_le_bytes())?;
        out.write_all(&[h.wire.id_bits, h.wire.pos_bits[0], h.wire.pos_bits[1]])?;
        out.write_all(&section_len(h.config.len())?.to_le_bytes())?;
        out.write_all(&h.config)?;
        out.write_all(&self.ticks.to_le_bytes())?;
        out.write_all(&self.final_hash.to_le_bytes())?;
        out.write_all(&section_len(self.hashes.len())?.to_le_bytes())?;
        for (tick, hash) in &self.hashes {
            out.write_all(&tick.to_le_bytes())?;
            out.write_all(&hash.to_le_bytes())?;
        }
        out.write_all(&section_len(self.steps.len())?.to_le_bytes())?;
        out.write_all(&self.steps)
    }

    /// Decodes a replay produced by [`Self::to_bytes`].
    ///
    /// # Errors
    ///
    /// Rejects other formats, versions and truncated or trailing data.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ReplayError> {
        let mut input = bytes;
        let replay = Self::read(&mut input).map_err(|error| {
            error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<ReplayError>())
                .cloned()
                .unwrap_or(ReplayError::Format("truncated"))
        })?;
        if !input.is_empty() {
            return Err(ReplayError::Format("trailing bytes"));
        }
        Ok(replay)
    }

    /// Reads one replay from a stream.
    ///
    /// # Errors
    ///
    /// Rejects other formats and versions, and propagates read failures, including a
    /// truncated stream.
    pub fn read(mut input: impl Read) -> io::Result<Self> {
        let mut magic = [0; 8];
        input.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(ReplayError::Format("not an Amper replay").into());
        }
        if u16::from_le_bytes(take(&mut input)?) != VERSION {
            return Err(ReplayError::Format("unsupported version").into());
        }
        let schema = u64::from_le_bytes(take(&mut input)?);
        let input_schema = u64::from_le_bytes(take(&mut input)?);
        let seed = u64::from_le_bytes(take(&mut input)?);
        let seats = u16::from_le_bytes(take(&mut input)?);
        let [id_bits, x_bits, y_bits] = take(&mut input)?;
        let config = read_section(&mut input)?;
        let ticks = u32::from_le_bytes(take(&mut input)?);
        let final_hash = u64::from_le_bytes(take(&mut input)?);
        let count = u32::from_le_bytes(take(&mut input)?);
        if count > ticks {
            return Err(ReplayError::Format("more hashes than ticks").into());
        }
        // The writer bounds the record count with section_len. Check the
        // padded in-memory byte size too, particularly on 32-bit targets.
        if count > MAX_SECTION || std::alloc::Layout::array::<(Tick, u64)>(count as usize).is_err()
        {
            return Err(ReplayError::Format("hash section too large").into());
        }
        let mut hashes = Vec::new();
        for _ in 0..count {
            let tick = u32::from_le_bytes(take(&mut input)?);
            let hash = u64::from_le_bytes(take(&mut input)?);
            if tick == 0 || tick > ticks || hashes.last().is_some_and(|&(last, _)| last >= tick) {
                return Err(ReplayError::Format("hash ticks out of order").into());
            }
            hashes
                .try_reserve(1)
                .map_err(|_| ReplayError::Format("hash section too large"))?;
            hashes.push((tick, hash));
        }
        let steps = read_section(&mut input)?;
        Ok(Self {
            header: Header {
                schema,
                seed,
                seats,
                wire: WireCx {
                    id_bits,
                    pos_bits: [x_bits, y_bits],
                },
                config,
            },
            input_schema,
            ticks,
            hashes,
            final_hash,
            steps,
        })
    }
}

fn section_len(len: usize) -> io::Result<u32> {
    u32::try_from(len)
        .ok()
        .filter(|&len| len <= MAX_SECTION)
        .ok_or_else(|| ReplayError::Format("section too large").into())
}

fn take<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_section(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let len = u32::from_le_bytes(take(input)?);
    if len > MAX_SECTION {
        return Err(ReplayError::Format("section too large").into());
    }
    let mut bytes = Vec::new();
    input.take(u64::from(len)).read_to_end(&mut bytes)?;
    if bytes.len() != len as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(bytes)
}

fn write_leb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn read_leb(bytes: &[u8], at: &mut usize) -> Result<u32, ReplayError> {
    let mut value = 0u64;
    for shift in (0..35).step_by(7) {
        let byte = *bytes
            .get(*at)
            .ok_or(ReplayError::Format("truncated inputs"))?;
        *at += 1;
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return u32::try_from(value).map_err(|_| ReplayError::Format("run too long"));
        }
    }
    Err(ReplayError::Format("run too long"))
}

/// Decodes a replay's per-tick inputs without a world, for a game that feeds them to its own
/// authority or presenter. Made by [`Replay::inputs`].
pub struct Inputs<'a, I> {
    replay: &'a Replay,
    inputs: Vec<I>,
    tick: Tick,
    cursor: usize,
    /// Unchanged ticks left before the next stored change, or `None` before it is read.
    run: Option<u32>,
}

impl Replay {
    /// A cursor over the inputs of every step, from tick zero.
    ///
    /// # Errors
    ///
    /// Rejects a replay recorded with another input encoding.
    pub fn inputs<I: Wire + Copy + Default>(&self) -> Result<Inputs<'_, I>, ReplayError> {
        if self.input_schema != I::SCHEMA {
            return Err(ReplayError::InputSchema {
                expected: I::SCHEMA,
                found: self.input_schema,
            });
        }
        Ok(Inputs {
            replay: self,
            inputs: vec![I::default(); usize::from(self.header.seats)],
            tick: 0,
            cursor: 0,
            run: None,
        })
    }
}

impl<I: Wire + Copy> Inputs<'_, I> {
    /// Steps decoded so far.
    pub fn tick(&self) -> Tick {
        self.tick
    }

    /// The inputs of the next step, one per seat, or `None` after the last step.
    ///
    /// # Errors
    ///
    /// Reports corrupt input data.
    pub fn next_step(&mut self) -> Result<Option<&[I]>, ReplayError> {
        if self.tick >= self.replay.ticks {
            return Ok(None);
        }
        let steps = &self.replay.steps;
        let run = match self.run {
            Some(run) => run,
            None if self.cursor < steps.len() => read_leb(steps, &mut self.cursor)?,
            None => u32::MAX,
        };
        if run == 0 {
            self.cursor += decode_step(
                &steps[self.cursor..],
                &mut self.inputs,
                &self.replay.header.wire,
            )?;
            self.run = None;
        } else {
            self.run = Some(run - 1);
        }
        self.tick += 1;
        Ok(Some(&self.inputs))
    }
}

/// Plays a [`Replay`] back through the game's [`Rules`], unpaced: each call steps as fast as
/// the rules allow.
pub struct Player<'a, R: Rules> {
    replay: &'a Replay,
    config: &'a R::Config,
    world: R,
    events: Vec<R::Event>,
    inputs: Inputs<'a, R::Input>,
    next_hash: usize,
}

impl<'a, R: Rules> Player<'a, R>
where
    R::Input: Wire,
{
    /// Rebuilds the tick-zero world from `config` and the replay's seed.
    ///
    /// # Errors
    ///
    /// Rejects a different input encoding or a divergent initial state for a zero-tick replay.
    pub fn new(replay: &'a Replay, config: &'a R::Config) -> Result<Self, ReplayError> {
        let player = Self {
            inputs: replay.inputs()?,
            replay,
            config,
            world: R::new(config, replay.header.seed),
            events: Vec::new(),
            next_hash: 0,
        };
        if replay.ticks == 0 {
            player.check(replay.final_hash)?;
        }
        Ok(player)
    }

    /// The world after the last step played.
    pub fn world(&self) -> &R {
        &self.world
    }

    /// The world, for a presenter that reads it between steps. Changing it makes later
    /// hashes differ.
    pub fn world_mut(&mut self) -> &mut R {
        &mut self.world
    }

    /// Steps played so far.
    pub fn tick(&self) -> Tick {
        self.inputs.tick
    }

    /// Steps in the replay.
    pub fn ticks(&self) -> Tick {
        self.replay.ticks
    }

    /// Inputs of the last step played, one per seat.
    pub fn inputs(&self) -> &[R::Input] {
        &self.inputs.inputs
    }

    /// Events the steps appended since the caller last cleared them.
    pub fn events(&mut self) -> &mut Vec<R::Event> {
        &mut self.events
    }

    /// Plays one step and checks its hash, if one was recorded. Returns false at the end.
    ///
    /// # Errors
    ///
    /// Reports corrupt inputs, or [`ReplayError::Diverged`] when the hash differs.
    pub fn step(&mut self) -> Result<bool, ReplayError> {
        let Some(inputs) = self.inputs.next_step()? else {
            return Ok(false);
        };
        self.world.step(inputs, &mut self.events);
        let tick = self.inputs.tick;
        if let Some(&(at, expected)) = self.replay.hashes.get(self.next_hash)
            && at == tick
        {
            self.next_hash += 1;
            self.check(expected)?;
        }
        if tick == self.replay.ticks {
            self.check(self.replay.final_hash)?;
        }
        Ok(true)
    }

    fn check(&self, expected: u64) -> Result<(), ReplayError> {
        let actual = self.world.hash();
        if actual != expected {
            return Err(ReplayError::Diverged {
                tick: self.inputs.tick,
                expected,
                actual,
            });
        }
        Ok(())
    }

    /// Plays forward to `tick`, or to the end if the replay is shorter. An earlier tick
    /// rebuilds the world and plays from tick zero. Clears the collected events first.
    ///
    /// # Errors
    ///
    /// Reports corrupt inputs or the first divergent tick.
    pub fn seek(&mut self, tick: Tick) -> Result<(), ReplayError> {
        if tick < self.tick() {
            *self = Self::new(self.replay, self.config)?;
        }
        self.events.clear();
        while self.tick() < tick && self.step()? {
            self.events.clear();
        }
        Ok(())
    }

    /// Plays every remaining step, verifying each recorded hash and the final one. Returns
    /// the number of steps played in total.
    ///
    /// # Errors
    ///
    /// Reports corrupt inputs or the first divergent tick.
    pub fn play_to_end(&mut self) -> Result<Tick, ReplayError> {
        self.seek(Tick::MAX)?;
        Ok(self.tick())
    }
}

fn decode_step<I: Wire>(bytes: &[u8], inputs: &mut [I], cx: &WireCx) -> Result<usize, ReplayError> {
    let bad = |_: Bad| ReplayError::Format("invalid inputs");
    let mut r = BitReader::new(bytes);
    let mut any = false;
    for input in inputs.iter_mut() {
        if r.read_bool().map_err(bad)? {
            *input = I::read(&mut r, cx).map_err(bad)?;
            any = true;
        }
    }
    if !any {
        return Err(ReplayError::Format("a stored tick changed no input"));
    }
    Ok(r.bits().div_ceil(8))
}

#[cfg(test)]
mod tests;
