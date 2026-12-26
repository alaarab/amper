//! Incremental APAK decoding and progressive texture delivery.

use std::ops::Range;

use amper_client_core::Error;

use super::{
    HEADER_SIZE, MAX_DECODED_SIZE, MAX_PACK_SIZE, TextureEntry, binary, payload_bounds,
    validate_transfer,
};
use crate::compression::FrameDecode;
use crate::texture::{MipHeader, MipIndex, validate_dfd};
use crate::{Mip, Model, Texture, TextureLayout, TextureSupport};

/// Incremental pack decoder. Push downloaded bytes and advance at most one decode unit at a time.
#[derive(Default)]
pub struct ZpakStream {
    input: Input,
    // Geometry and texture levels never decode at the same time.
    frame: Option<FrameDecode>,
    model: Option<Model>,
    entries: Vec<TextureEntry>,
    offset: usize,
    decoded: usize,
    texture_header: Option<TextureHeader>,
    texture: Option<TextureState>,
    mips: Vec<Mip>,
    support: Option<TextureSupport>,
}

/// What is known about the pack's total length before its bytes arrive.
#[derive(Clone, Copy, Default)]
enum SourceLen {
    /// Nothing: the buffer grows with the bytes received, never with what a header claims.
    #[default]
    Unknown,
    /// A length the transport reported but does not guarantee, such as `Content-Length`.
    Hint(usize),
    /// The pack is exactly this long, so a section that claims to end past it is corrupt.
    Exact(usize),
}

/// The least an input buffer of unknown source length grows by.
const MIN_UNSIZED_GROWTH: usize = 64 * 1024;

#[derive(Default)]
struct Input {
    bytes: Vec<u8>,
    start: usize,
    cursor: usize,
    needed: usize,
    source: SourceLen,
}

impl Input {
    fn end(&self) -> usize {
        self.start + self.bytes.len()
    }

    fn available(&mut self, end: usize) -> bool {
        self.needed = end.saturating_sub(self.end());
        self.needed == 0
    }

    fn position(&self) -> usize {
        self.start + self.cursor
    }

    /// Discard legal section padding in bounded chunks.
    fn skip(&mut self, end: usize) -> bool {
        if self.position() == end {
            return true;
        }
        let next = end.min(self.position() + 64 * 1024);
        if self.available(next) {
            self.discard(next);
        }
        self.position() == end
    }

    fn wait_step(&self) -> PackStep<'static> {
        if self.needed == 0 {
            PackStep::Decoding
        } else {
            PackStep::NeedBytes
        }
    }

    fn slice(&self, range: Range<usize>) -> &[u8] {
        &self.bytes[range.start - self.start..range.end - self.start]
    }

    fn discard(&mut self, end: usize) {
        self.cursor = end - self.start;
        if end == self.end() {
            self.bytes = Vec::new();
            self.start = end;
            self.cursor = 0;
        }
    }

    fn take(&mut self, range: Range<usize>) -> Vec<u8> {
        if range.start == self.start && range.end == self.end() {
            self.start = range.end;
            self.cursor = 0;
            return std::mem::take(&mut self.bytes);
        }
        let bytes = self.slice(range.clone()).to_vec();
        self.discard(range.end);
        bytes
    }

    /// Fails when a section's declared end lies past a pack of known length, before any of it is buffered.
    fn check_section(&self, section: &str, end: usize) -> Result<(), Error> {
        match self.source {
            SourceLen::Exact(len) if end > len => Err(format!(
                "APAK {section} claims to end at byte {end} but the pack has {len} bytes"
            )
            .into()),
            _ => Ok(()),
        }
    }

    /// Makes room for `len` bytes now. `needed` is the distance to the next decode boundary, which comes from
    /// sizes the pack declares: it is reserved whole only when the source is known to hold that many bytes.
    /// Otherwise the buffer doubles, so its capacity stays within twice the bytes actually received.
    fn reserve(&mut self, len: usize, needed: usize) {
        let want = needed.max(len);
        if self.bytes.len() + want > self.bytes.capacity() && self.cursor != 0 {
            self.bytes.copy_within(self.cursor.., 0);
            self.bytes.truncate(self.bytes.len() - self.cursor);
            self.start += self.cursor;
            self.cursor = 0;
        }
        let backed = match self.source {
            SourceLen::Exact(source) | SourceLen::Hint(source) => self.end() + want <= source,
            SourceLen::Unknown => false,
        };
        let grow = if backed {
            want
        } else if self.bytes.capacity() - self.bytes.len() >= len {
            return;
        } else {
            want.min(len.max(self.bytes.capacity().max(MIN_UNSIZED_GROWTH)))
        };
        self.bytes.reserve_exact(grow);
    }
}

struct TextureHeader {
    start: usize,
    end: usize,
    header: MipHeader,
    index: Option<MipIndex>,
}

struct TextureState {
    start: usize,
    end: usize,
    index: MipIndex,
    /// Larger levels are stepped over.
    first: usize,
}

/// Progress reported by one call to [`ZpakStream::advance`].
#[derive(Debug)]
pub enum PackStep<'a> {
    /// The decoder needs more input before it can continue.
    NeedBytes,
    /// Decoding made progress and can continue with another call to `advance`.
    Decoding,
    /// Geometry and material bindings are ready, before any textures.
    Model,
    /// One texture has all its declared levels. Levels moved out with `take_mip` retain
    /// only their dimensions. More textures may follow.
    Texture,
    /// A decoded mip is ready for upload. Smaller levels arrive first.
    Mip {
        /// Zero-based texture index in the pack.
        texture: u32,
        /// Mip level, with zero denoting full resolution.
        level: u32,
        /// Layout of the whole texture containing this level.
        layout: TextureLayout,
        /// Dimensions in pixels and decoded bytes for this level.
        mip: &'a Mip,
    },
    /// The model and all declared textures have been decoded.
    Complete,
}

impl ZpakStream {
    /// A decoder for a pack of exactly `len` bytes. A section whose declared size runs past the pack fails at once
    /// with an error naming both, and input buffers are sized for a whole decode unit without regrowth.
    pub fn with_source_len(len: usize) -> Self {
        Self::with_source(SourceLen::Exact(len))
    }

    /// A decoder for a pack the transport expects to be `len` bytes without guaranteeing it (a `Content-Length`,
    /// which counts encoded bytes when the response is compressed). Input buffers are sized up front for decode
    /// units that fit in `len`; nothing is rejected on its account.
    pub fn with_source_hint(len: usize) -> Self {
        Self::with_source(SourceLen::Hint(len))
    }

    fn with_source(source: SourceLen) -> Self {
        Self {
            input: Input {
                source,
                ..Input::default()
            },
            ..Self::default()
        }
    }

    /// Leaves out the levels such a device never uses, without unpacking them, and converts a
    /// texture it cannot take as [`Texture::to_rgba8_half`] does. For a reader of whole models.
    pub(crate) fn set_support(&mut self, support: Option<TextureSupport>) {
        self.support = support;
    }

    /// Appends the next contiguous chunk of pack bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if the cumulative input would exceed 512 MiB.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.push_with(bytes.len(), |out| {
            out.copy_from_slice(bytes);
            Ok(())
        })
    }

    /// Appends directly into the input buffer, without an intermediate transport copy.
    pub fn push_with(
        &mut self,
        len: usize,
        fill: impl FnOnce(&mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Assets);
        if self.input.end().saturating_add(len) > MAX_PACK_SIZE {
            return Err("APAK exceeds the size limit".into());
        }
        self.input.reserve(len, self.input.needed);
        let start = self.input.bytes.len();
        self.input.bytes.resize(start + len, 0);
        if let Err(error) = fill(&mut self.input.bytes[start..]) {
            self.input.bytes.truncate(start);
            return Err(error);
        }
        self.input.needed = self.input.needed.saturating_sub(len);
        Ok(())
    }

    /// Bytes to the next decode boundary, after `NeedBytes`.
    pub fn input_needed(&self) -> usize {
        self.input.needed
    }

    /// Source payload still owned by the decoder, including the active model or texture frame.
    pub fn source_capacity(&self) -> usize {
        self.input.bytes.capacity() + self.frame.as_ref().map_or(0, FrameDecode::source_capacity)
    }

    /// Decoded bytes to reserve before starting the next mip. Keep the reservation across
    /// [`PackStep::Decoding`] until [`PackStep::Mip`] delivers the level.
    pub fn next_mip_bytes(&self) -> Option<usize> {
        let state = self.texture.as_ref()?;
        let level = state.index.len().checked_sub(self.mips.len() + 1)?;
        let (range, decoded) = state.index.level_range(level);
        (state.start + range.start == self.input.position()
            && state.start + range.end <= self.input.end())
        .then_some(decoded)
    }

    /// Runs one decode step, returning [`PackStep::NeedBytes`] when input runs short.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid or unsupported data, sections beyond an exact
    /// source length, exceeded size limits or trailing bytes. A length hint only affects allocation.
    pub fn advance(&mut self) -> Result<PackStep<'_>, Error> {
        #[cfg(all(target_arch = "wasm32", feature = "load-profile"))]
        let _timer = crate::load_profile::Stage::Decode.time();
        if self.model.is_none() {
            amper_client_core::heap_scope!(Assets);
            if self.offset == 0 {
                if !self.input.available(HEADER_SIZE) {
                    return Ok(PackStep::NeedBytes);
                }
                (self.offset, self.decoded) = payload_bounds(self.input.slice(0..HEADER_SIZE))?;
                self.input.check_section("model section", self.offset)?;
                self.input.discard(HEADER_SIZE);
            }
            if self.frame.is_none() {
                if !self.input.available(self.offset) {
                    return Ok(PackStep::NeedBytes);
                }
                if self.input.start > HEADER_SIZE {
                    return Err("invalid APAK model frame".into());
                }
                let packed = self.input.take(HEADER_SIZE..self.offset);
                self.frame = Some(FrameDecode::new(packed, self.decoded)?);
            }
            let frame = self.frame.as_mut().expect("initialized model frame");
            let Some(payload) = frame.advance()? else {
                return Ok(PackStep::Decoding);
            };
            self.frame = None;
            let (model, entries) = binary::read_model(&payload)?;
            self.model = Some(model);
            self.entries = entries;
            return Ok(PackStep::Model);
        }

        amper_client_core::heap_scope!(TextureStream);
        let model = self.model.as_mut().expect("decoded model");
        let texture = model.textures.len();
        let Some(entry) = self.entries.get(texture) else {
            if self.input.end() > self.offset {
                return Err("trailing bytes in APAK".into());
            }
            return Ok(PackStep::Complete);
        };
        if self.texture.is_none() {
            let header = if let Some(header) = &mut self.texture_header {
                header
            } else {
                let start = self.offset + 4;
                let header_end = start + ktx2::Header::LENGTH;
                if header_end > MAX_PACK_SIZE {
                    return Err("truncated APAK texture".into());
                }
                if !self.input.available(header_end) {
                    return Ok(PackStep::NeedBytes);
                }
                let length =
                    u32::from_le_bytes(self.input.slice(self.offset..start).try_into()?) as usize;
                let end = start
                    .checked_add(length)
                    .filter(|&end| end <= MAX_PACK_SIZE)
                    .ok_or("APAK texture exceeds the size limit")?;
                self.input.check_section("texture", end)?;
                let header = MipHeader::from_bytes(self.input.slice(start..header_end), length)?;
                self.input.discard(header_end);
                self.texture_header.insert(TextureHeader {
                    start,
                    end,
                    header,
                    index: None,
                })
            };
            let TextureHeader {
                start,
                end,
                header: meta,
                index,
            } = header;
            if index.is_none() {
                let index_end = *start + meta.index_end;
                if !self.input.available(index_end) {
                    return Ok(PackStep::NeedBytes);
                }
                let index_start = *start + ktx2::Header::LENGTH;
                *index =
                    Some(meta.read_index(self.input.slice(index_start..index_end), *end - *start)?);
                self.input.discard(index_end);
            }
            let dfd = *start + meta.dfd.start..*start + meta.dfd.end;
            if !self.input.skip(dfd.start) {
                return Ok(self.input.wait_step());
            }
            if !self.input.available(dfd.end) {
                return Ok(PackStep::NeedBytes);
            }
            validate_dfd(self.input.slice(dfd.clone()))?;
            let index = index.as_ref().expect("parsed texture index");
            validate_transfer(index.layout().format, entry.usage)?;
            self.decoded = self
                .decoded
                .checked_add(index.decoded_size()?)
                .filter(|&size| size <= MAX_DECODED_SIZE)
                .ok_or("APAK exceeds the decoded size limit")?;
            self.input.discard(dfd.end);
            let TextureHeader {
                start, end, index, ..
            } = self.texture_header.take().expect("parsed texture header");
            let index = index.expect("parsed texture index");
            self.texture = Some(TextureState {
                start,
                end,
                first: self
                    .support
                    .map_or(0, |support| support.first_level(index.layout())),
                index,
            });
            self.offset = end;
            return Ok(PackStep::Decoding);
        }
        let state = self.texture.as_ref().expect("indexed texture");
        if self.mips.len() < state.index.len() - state.first {
            let level = state.index.len() - self.mips.len() - 1;
            let (range, decoded) = state.index.level_range(level);
            let range = state.start + range.start..state.start + range.end;
            if self.frame.is_none() {
                if self.input.position() > range.start {
                    return Err("invalid APAK texture frame".into());
                }
                if self.input.position() != range.start {
                    self.input.skip(range.start);
                    return Ok(self.input.wait_step());
                }
                if !self.input.available(range.end) {
                    return Ok(PackStep::NeedBytes);
                }
                if decoded > crate::compression::STEP && state.index.is_supercompressed() {
                    self.frame = Some(FrameDecode::new(self.input.take(range.clone()), decoded)?);
                }
            }
            let layout = state.index.layout();
            let mip = if let Some(frame) = &mut self.frame {
                let Some(bytes) = frame.advance()? else {
                    return Ok(PackStep::Decoding);
                };
                self.frame = None;
                Mip {
                    width: (layout.width >> level).max(1),
                    height: (layout.height >> level).max(1),
                    bytes,
                }
            } else {
                let mip = state
                    .index
                    .read_level(level, self.input.slice(range.clone()))?;
                self.input.discard(range.end);
                mip
            };
            self.mips.push(mip);
            return Ok(PackStep::Mip {
                texture: texture as u32,
                level: level as u32,
                layout,
                mip: self.mips.last().expect("appended mip"),
            });
        }
        if !self.input.skip(state.end) {
            return Ok(self.input.wait_step());
        }
        self.mips.reverse();
        let mut texture = Texture {
            name: entry.name.clone(),
            usage: entry.usage,
            format: state.index.layout().format,
            mips: std::mem::take(&mut self.mips),
        };
        if self
            .support
            .is_some_and(|support| !support.takes(texture.format))
        {
            texture = if state.first == 0 {
                texture.to_rgba8_half()?
            } else {
                texture.to_rgba8_full()?
            };
        }
        model.textures.push(texture);
        self.texture = None;
        Ok(PackStep::Texture)
    }

    /// Geometry and material bindings become available when the model section is decoded.
    pub fn model(&self) -> Option<&Model> {
        self.model.as_ref()
    }

    /// Moves the geometry out at `Model`. The completed pack will carry only its textures.
    pub fn take_geometry(&mut self) -> Option<Model> {
        self.model.as_mut().map(std::mem::take)
    }

    /// Moves the last published mip out, leaving its dimensions on the completed model.
    pub fn take_mip(&mut self) -> Option<Mip> {
        let mip = self.mips.last_mut()?;
        Some(Mip {
            width: mip.width,
            height: mip.height,
            bytes: std::mem::take(&mut mip.bytes),
        })
    }

    /// Decodes the remaining buffered input and returns the model without any
    /// geometry or mip bytes already taken by the caller.
    ///
    /// # Errors
    ///
    /// Returns an error if decoding fails or the pack needs more input.
    pub fn finish(mut self) -> Result<Model, Error> {
        loop {
            match self.advance()? {
                PackStep::Complete => return self.model.ok_or_else(|| "APAK has no model".into()),
                PackStep::NeedBytes => return Err("truncated APAK data".into()),
                _ => {}
            }
        }
    }
}
