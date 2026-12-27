//! Opt-in pack scheduling. Reservations do no IO. Only a successful playable
//! present makes secondary requests eligible for dispatch.
use std::{cmp::Reverse, collections::BTreeMap};

use super::{Assets, DataPath, Error, FileId, FileState, ModelId};

/// A first-frame dependency set and its secondary downloads.
#[derive(Clone, Copy, Debug)]
pub struct StreamPack {
    owner: u64,
    index: usize,
}

#[derive(Default)]
pub(super) struct Streams {
    packs: Vec<Pack>,
    armed: Vec<usize>,
    next: u64,
    ready: BTreeMap<(Reverse<u8>, u64), Work>,
    active: Vec<WorkId>,
}

struct Pack {
    models: Vec<ModelId>,
    files: Vec<FileId>,
    waiting: Option<Vec<(u8, u64, Work)>>,
    armed: bool,
}

enum Work {
    Model(ModelId),
    File(FileId, DataPath),
}

enum WorkId {
    Model(ModelId),
    File(FileId),
}

impl Streams {
    /// Drops a file that has not started, with the bytes its path may hold.
    pub(super) fn forget_file(&mut self, file: FileId) {
        let keep = |work: &Work| !matches!(work, Work::File(id, _) if *id == file);
        for waiting in self.packs.iter_mut().filter_map(|p| p.waiting.as_mut()) {
            waiting.retain(|(_, _, work)| keep(work));
        }
        self.ready.retain(|_, work| keep(work));
    }
}

impl Assets {
    /// Declare the already requested assets needed to play. Secondary requests
    /// stay dormant until a frame marked with [Self::mark_playable] presents.
    pub fn stream_pack(&mut self, models: &[ModelId], files: &[FileId]) -> StreamPack {
        let index = self.streams.packs.len();
        self.streams.packs.push(Pack {
            models: models.to_vec(),
            files: files.to_vec(),
            waiting: Some(Vec::new()),
            armed: false,
        });
        StreamPack {
            owner: self.files.owner,
            index,
        }
    }

    fn stream(&self, id: StreamPack) -> Option<&Pack> {
        self.streams
            .packs
            .get(id.index)
            .filter(|_| id.owner == self.files.owner)
    }

    fn validate_stream(&self, id: StreamPack) -> Result<(), Error> {
        if self.stream(id).is_none_or(|p| p.waiting.is_none()) {
            return Err("unknown or already started stream pack".into());
        }
        Ok(())
    }

    fn enqueue(&mut self, id: StreamPack, priority: u8, work: Work) {
        let streams = &mut self.streams;
        streams.packs[id.index]
            .waiting
            .as_mut()
            .expect("validated pack")
            .push((priority, streams.next, work));
        streams.next += 1;
    }

    /// Reserve a separate model pack, including its streamed texture mips.
    /// Larger priorities start earlier, with ties in declaration order.
    pub fn defer_model(
        &mut self,
        pack: StreamPack,
        path: DataPath,
        priority: u8,
    ) -> Result<ModelId, Error> {
        self.validate_stream(pack)?;
        let id = self.reserve_path(path, None, true)?;
        self.enqueue(pack, priority, Work::Model(id));
        Ok(id)
    }

    /// Reserve audio or other bytes. [Self::file] reports Loading until the
    /// result is published. Releasing a queued file cancels its read.
    pub fn defer_file(
        &mut self,
        pack: StreamPack,
        path: DataPath,
        priority: u8,
    ) -> Result<FileId, Error> {
        self.validate_stream(pack)?;
        let id = self.reserve_file(&path);
        self.enqueue(pack, priority, Work::File(id, path));
        Ok(id)
    }

    /// Call from presentation on each playable frame. Returns false for an
    /// unknown pack or while a required asset is missing. A skipped frame
    /// cannot open the queue.
    pub fn mark_playable(&mut self, id: StreamPack) -> bool {
        let Some(pack) = self.stream(id) else {
            return false;
        };
        if pack.waiting.is_none() {
            return true;
        }
        if !pack.models.iter().all(|&id| self.model_complete(id))
            || !pack
                .files
                .iter()
                .all(|&id| matches!(self.file(id), FileState::Ready(_)))
        {
            return false;
        }
        if !pack.armed {
            self.streams.packs[id.index].armed = true;
            self.streams.armed.push(id.index);
        }
        true
    }

    /// Runtime hook. Start at most one request per presented scene frame and
    /// allow at most two secondary loads to compete for the existing budgets.
    #[doc(hidden)]
    pub fn finish_stream_frame(&mut self, presented: bool) {
        if self.streams.armed.is_empty() && self.streams.ready.is_empty() {
            return;
        }
        amper_client_core::heap_scope!(Assets);
        let streams = &mut self.streams;
        for index in streams.armed.drain(..) {
            let pack = &mut streams.packs[index];
            pack.armed = false;
            if presented {
                for (priority, order, work) in pack.waiting.take().expect("armed pack") {
                    streams.ready.insert((Reverse(priority), order), work);
                }
                pack.models = Vec::new();
                pack.files = Vec::new();
            }
        }
        if !presented || streams.ready.is_empty() {
            return;
        }
        let mut active = std::mem::take(&mut streams.active);
        active.retain(|id| match *id {
            WorkId::File(id) => matches!(self.file(id), FileState::Loading),
            WorkId::Model(id) => {
                self.requested_revision(id).is_some()
                    && !self.model_complete(id)
                    && self.error(id).is_none()
            }
        });
        self.streams.active = active;
        if self.streams.active.len() >= 2 {
            return;
        }
        while let Some((_, work)) = self.streams.ready.pop_first() {
            let started = match work {
                Work::Model(id) => {
                    if self.requested_revision(id).is_some() {
                        continue;
                    }
                    if let Err(error) = self.load(id) {
                        self.slots[id.0 as usize].error = Some(error.to_string());
                        continue;
                    }
                    WorkId::Model(id)
                }
                Work::File(id, path) => {
                    if matches!(self.file(id), FileState::Released) {
                        continue;
                    }
                    self.start_file(id, path);
                    WorkId::File(id)
                }
            };
            self.streams.active.push(started);
            break;
        }
    }
}
