//! Snapshot body and stream keyframe encoding.

use crate::{
    event_ring::{EventWire, Reliable, Sequenced, Timed},
    header::{Protocol, SnapshotHeader, SnapshotPrefix},
    slots::{Despawn, NetId, QPos, Slots, read_slot, slot_bits, write_slot},
    transport::{MAX_DATAGRAM, MAX_KEYFRAME},
};
use amper_core::{
    Tick,
    wire::{Bad, BitReader, BitWriter, Delta, Full, WireCx},
};
use arrayvec::ArrayVec;

pub const KEYFRAME: u8 = 3;
pub const MAX_CUES: usize = 63;

pub trait Entity: Delta {
    fn net_id(&self) -> NetId;
    fn priority(&self, focus: QPos) -> f32;

    /// Optional pose at the snapshot tick, used by remote interpolation.
    fn motion(&self, _tick: Tick) -> Option<crate::client::interpolation::Motion> {
        None
    }

    /// Interpolate continuous presentation fields between samples of this entity.
    /// Discrete fields stay on the older sample by default.
    fn interpolate(&self, _next: &Self, _fraction: f32) -> Self {
        self.clone()
    }
}

/// The empty entity: a game with no replicated units or effects can use `()`.
///
/// Nothing ever fills a unit or effect slot with it, so its net id is only a
/// placeholder that is never written; 0 is reserved for "no entity".
impl Entity for () {
    fn net_id(&self) -> NetId {
        1
    }

    fn priority(&self, _: QPos) -> f32 {
        1.0
    }
}

#[derive(Clone)]
pub struct Frame<F, U, X, const NU: usize = 128, const NX: usize = 128> {
    pub fixed: F,
    pub units: Slots<U, NU>,
    pub effects: Slots<X, NX>,
}

impl<F: Default, U, X, const NU: usize, const NX: usize> Default for Frame<F, U, X, NU, NX> {
    fn default() -> Self {
        Self {
            fixed: F::default(),
            units: Slots::default(),
            effects: Slots::default(),
        }
    }
}

impl<F: Delta, U: Entity, X: Entity, const NU: usize, const NX: usize> Frame<F, U, X, NU, NX> {
    /// How many units and effects the view has.
    pub(crate) fn entity_count(&self) -> usize {
        self.units.entities.iter().flatten().count()
            + self.effects.entities.iter().flatten().count()
    }

    pub fn same(&self, other: &Self) -> bool {
        self.fixed.same(&other.fixed)
            && same_table(&self.units, &other.units)
            && same_table(&self.effects, &other.effects)
    }
}

fn same_table<E: Entity, const N: usize>(a: &Slots<E, N>, b: &Slots<E, N>) -> bool {
    a.stale == b.stale
        && a.despawned == b.despawned
        && a.entities
            .iter()
            .zip(&b.entities)
            .all(|(a, b)| match (a, b) {
                (Some(a), Some(b)) => a.net_id() == b.net_id() && a.same(b),
                (None, None) => true,
                _ => false,
            })
}

/// A default value on the heap. It is built in a stack frame of its own, which is gone when the next
/// one is built: the main thread of an iPhone app has 1 MB of stack.
#[inline(never)]
pub(crate) fn boxed<T: Default>() -> Box<T> {
    Box::default()
}

/// A droppable presentation event carried in a snapshot. Cues are budgeted by
/// [`Cue::priority`] and are never resent, so a game uses them for cosmetics only.
#[derive(Clone)]
pub struct Cue<E> {
    pub item: Timed<E>,
    pub priority: f32,
}

pub struct Snapshot<V, E> {
    pub view: V,
    pub events: Reliable<E>,
    pub cues: ArrayVec<Timed<E>, MAX_CUES>,
}

impl<V: Default, E> Default for Snapshot<V, E> {
    fn default() -> Self {
        Self {
            view: V::default(),
            events: Reliable::new(),
            cues: ArrayVec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Sections {
    pub header: usize,
    pub fixed: usize,
    pub events: usize,
    pub units: usize,
    pub effects: usize,
    pub cues: usize,
}

impl Sections {
    /// Each section's exact bit count; datagrams additionally contain up to seven zero pad bits.
    pub fn bits(self) -> [usize; 6] {
        [
            self.header,
            self.fixed,
            self.events,
            self.units,
            self.effects,
            self.cues,
        ]
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Record<'a, E> {
    Update { base: &'a E, current: &'a E },
    Spawn(&'a E),
    Despawn(Despawn),
}

impl<'a, E: Entity> Record<'a, E> {
    pub(crate) fn between(
        base: Option<&'a E>,
        current: Option<&'a E>,
        reason: Despawn,
    ) -> Option<Self> {
        match (base, current) {
            (Some(base), Some(current)) if base.net_id() == current.net_id() => {
                (!current.same(base)).then_some(Self::Update { base, current })
            }
            (_, Some(current)) => Some(Self::Spawn(current)),
            (Some(_), None) => Some(Self::Despawn(reason)),
            (None, None) => None,
        }
    }

    pub(crate) fn write<const N: usize>(
        &self,
        slot: usize,
        w: &mut BitWriter<'_>,
        cx: &WireCx,
    ) -> Result<(), Full> {
        write_slot::<N>(w, slot)?;
        match self {
            Self::Update { base, current } => {
                w.write_bits(0, 2)?;
                current.write_change(base, w, cx)
            }
            Self::Spawn(value) => {
                w.write_bits(1, 2)?;
                value.write_spawn(w, cx)
            }
            Self::Despawn(reason) => {
                w.write_bits(2, 2)?;
                w.write_bits(*reason as u64, 2)
            }
        }
    }
}

// M2 uses eight count bits for up to 128 slots. Larger tables use the
// minimum count width that can also represent a completely full keyframe.
pub(crate) const fn record_count_bits<const N: usize>() -> u8 {
    let bits = (usize::BITS - N.leading_zeros()) as u8;
    if bits > 8 { bits } else { 8 }
}

fn read_table_into<E: Entity, const N: usize>(
    r: &mut BitReader<'_>,
    base: Option<&Slots<E, N>>,
    cx: &WireCx,
    out: &mut Slots<E, N>,
) -> Result<(), Bad> {
    let count = r.read_bits(record_count_bits::<N>())? as usize;
    if count > N {
        return Err(Bad);
    }
    let mut seen = [false; N];
    if let Some(base) = base {
        out.entities.clone_from_slice(&base.entities);
    } else {
        out.entities.fill_with(|| None);
    }
    out.stale.fill(false);
    out.despawned.fill(None);
    for _ in 0..count {
        let slot = read_slot::<N>(r)?;
        if std::mem::replace(&mut seen[slot], true) {
            return Err(Bad);
        }
        let old = base.and_then(|base| base.entities[slot].as_ref());
        out.entities[slot] = match r.read_bits(2)? {
            0 => {
                let old = old.ok_or(Bad)?;
                let updated = E::read_change(old, r, cx)?;
                if updated.net_id() != old.net_id() {
                    return Err(Bad);
                }
                Some(updated)
            }
            1 => {
                let spawned = E::read_spawn(r, cx)?;
                if old.is_some_and(|old| old.net_id() == spawned.net_id()) {
                    return Err(Bad);
                }
                Some(spawned)
            }
            2 if old.is_some() => {
                out.despawned[slot] = Some(match r.read_bits(2)? {
                    0 => Despawn::Removed,
                    1 => Despawn::Hidden,
                    2 => Despawn::OutOfRange,
                    _ => return Err(Bad),
                });
                None
            }
            _ => return Err(Bad),
        };
    }
    if r.read_bool()? {
        if base.is_none() {
            return Err(Bad);
        }
        let count = r.read_bits(slot_bits::<N>())? as usize + 1;
        if count > N {
            return Err(Bad);
        }
        for _ in 0..count {
            let slot = read_slot::<N>(r)?;
            if std::mem::replace(&mut seen[slot], true) {
                return Err(Bad);
            }
            out.stale[slot] = true;
        }
    }
    Ok(())
}

pub(crate) fn write_deferred<const N: usize>(
    w: &mut BitWriter<'_>,
    slots: &[bool; N],
) -> Result<(), Full> {
    let count = slots.iter().filter(|&&stale| stale).count();
    w.write_bool(count != 0)?;
    if count != 0 {
        w.write_bits((count - 1) as u64, slot_bits::<N>())?;
        for (slot, &stale) in slots.iter().enumerate() {
            if stale {
                write_slot::<N>(w, slot)?;
            }
        }
    }
    Ok(())
}

fn read_events_into<E: EventWire>(
    r: &mut BitReader<'_>,
    tick: Tick,
    cx: &WireCx,
    keyframe: bool,
    events: &mut Reliable<E>,
) -> Result<(), Bad> {
    events.clear();
    if r.read_bool()? {
        if keyframe {
            return Err(Bad);
        }
        let start = r.bits() - 1;
        let first = r.read_bits(16)? as u16;
        let count = r.read_bits(6)? as u16 + 1;
        for index in 0..count {
            events.push(Sequenced {
                seq: first.wrapping_add(index),
                item: Timed::read(tick, r, cx)?,
            });
            if r.bits() - start > crate::event_ring::EVENT_BUDGET * 8 {
                return Err(Bad);
            }
        }
    }
    Ok(())
}

fn read_body_into<
    F: Delta,
    U: Entity,
    X: Entity,
    E: EventWire,
    const NU: usize,
    const NX: usize,
>(
    mut r: BitReader<'_>,
    base: Option<&Frame<F, U, X, NU, NX>>,
    tick: Tick,
    cx: &WireCx,
    out: &mut Snapshot<Frame<F, U, X, NU, NX>, E>,
) -> Result<(), Bad> {
    out.view.fixed = match base {
        Some(base) => F::read_change(&base.fixed, &mut r, cx)?,
        None => F::read_change(&F::default(), &mut r, cx)?,
    };
    read_events_into(&mut r, tick, cx, base.is_none(), &mut out.events)?;
    read_table_into(
        &mut r,
        base.map(|base| &base.units),
        cx,
        &mut out.view.units,
    )?;
    read_table_into(
        &mut r,
        base.map(|base| &base.effects),
        cx,
        &mut out.view.effects,
    )?;
    let count = r.read_bits(6)? as usize;
    if base.is_none() && count != 0 {
        return Err(Bad);
    }
    out.cues.clear();
    for _ in 0..count {
        out.cues.push(Timed::read(tick, &mut r, cx)?);
    }
    r.finish()
}

#[allow(clippy::type_complexity)]
pub fn read_snapshot<
    F: Delta,
    U: Entity,
    X: Entity,
    E: EventWire,
    const NU: usize,
    const NX: usize,
>(
    bytes: &[u8],
    protocol: Protocol,
    base_tick: Tick,
    base: &Frame<F, U, X, NU, NX>,
    cx: &WireCx,
) -> Result<(SnapshotHeader, Snapshot<Frame<F, U, X, NU, NX>, E>), Bad> {
    let mut body = Snapshot::default();
    let header = read_snapshot_into(bytes, protocol, base_tick, base, cx, &mut body)?;
    Ok((header, body))
}

/// Decode into reusable storage. On error the output may have been partly overwritten.
pub fn read_snapshot_into<
    F: Delta,
    U: Entity,
    X: Entity,
    E: EventWire,
    const NU: usize,
    const NX: usize,
>(
    bytes: &[u8],
    protocol: Protocol,
    base_tick: Tick,
    base: &Frame<F, U, X, NU, NX>,
    cx: &WireCx,
    out: &mut Snapshot<Frame<F, U, X, NU, NX>, E>,
) -> Result<SnapshotHeader, Bad> {
    if bytes.len() > MAX_DATAGRAM {
        return Err(Bad);
    }
    let mut r = BitReader::new(bytes);
    let prefix = SnapshotPrefix::read(&mut r, protocol)?;
    let header = prefix.read_body(&mut r, base_tick)?;
    read_body_into(r, Some(base), header.tick, cx, out)?;
    Ok(header)
}

fn write_spawns<E: Entity, const N: usize>(
    w: &mut BitWriter<'_>,
    table: &Slots<E, N>,
    cx: &WireCx,
) -> Result<(), Full> {
    w.write_bits(
        table.entities.iter().flatten().count() as u64,
        record_count_bits::<N>(),
    )?;
    for (slot, entity) in table.entities.iter().enumerate() {
        if let Some(entity) = entity {
            Record::Spawn(entity).write::<N>(slot, w, cx)?;
        }
    }
    w.write_bool(false)
}

pub fn write_keyframe<F: Delta, U: Entity, X: Entity, const NU: usize, const NX: usize>(
    buffer: &mut [u8],
    version: u8,
    seq: u16,
    tick: Tick,
    view: &Frame<F, U, X, NU, NX>,
    cx: &WireCx,
) -> Result<usize, Full> {
    let budget = buffer.len().min(MAX_KEYFRAME);
    let mut w = BitWriter::new(&mut buffer[..budget]);
    w.write_bits(version.into(), 8)?;
    w.write_bits(KEYFRAME.into(), 8)?;
    w.write_bits(seq.into(), 16)?;
    w.write_bits(tick.into(), 32)?;
    view.fixed.write_change(&F::default(), &mut w, cx)?;
    w.write_bool(false)?;
    write_spawns(&mut w, &view.units, cx)?;
    write_spawns(&mut w, &view.effects, cx)?;
    w.write_bits(0, 6)?;
    Ok(w.finish().len())
}

#[allow(clippy::type_complexity)]
pub fn read_keyframe<F: Delta, U: Entity, X: Entity, const NU: usize, const NX: usize>(
    bytes: &[u8],
    version: u8,
    cx: &WireCx,
) -> Result<(u16, Tick, Frame<F, U, X, NU, NX>), Bad> {
    let mut body = Snapshot::<_, bool>::default();
    let (seq, tick) = read_keyframe_into(bytes, version, cx, &mut body)?;
    Ok((seq, tick, body.view))
}

/// Decode into reusable storage. On error the output may have been partly overwritten.
pub fn read_keyframe_into<
    F: Delta,
    U: Entity,
    X: Entity,
    E: EventWire,
    const NU: usize,
    const NX: usize,
>(
    bytes: &[u8],
    version: u8,
    cx: &WireCx,
    out: &mut Snapshot<Frame<F, U, X, NU, NX>, E>,
) -> Result<(u16, Tick), Bad> {
    if bytes.len() > MAX_KEYFRAME {
        return Err(Bad);
    }
    let mut r = BitReader::new(bytes);
    if r.read_bits(8)? != u64::from(version) || r.read_bits(8)? != u64::from(KEYFRAME) {
        return Err(Bad);
    }
    let seq = r.read_bits(16)? as u16;
    let tick = r.read_bits(32)? as Tick;
    read_body_into(r, None, tick, cx, out)?;
    Ok((seq, tick))
}
