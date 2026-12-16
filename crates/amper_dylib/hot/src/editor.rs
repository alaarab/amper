use amper_edit::{Entity, RenderDescription, SceneAdapter};
use std::{io, path::Path};

impl super::Reload {
    pub fn editor_scene<'a>(
        &'a mut self,
        base: &'a mut dyn SceneAdapter,
        playing: bool,
    ) -> impl SceneAdapter + 'a {
        LiveScene {
            base,
            game: self,
            playing,
        }
    }
}
// Session-only projection of the running simulation.
struct LiveScene<'a> {
    base: &'a mut dyn SceneAdapter,
    game: &'a mut super::Reload,
    playing: bool,
}
impl SceneAdapter for LiveScene<'_> {
    fn parent_frame(&self, id: &str) -> Option<(bool, amper_edit::Transform)> {
        if self.playing
            && let Some(pose) = self.game.live_frame(id)
        {
            return Some((false, pose));
        }
        self.base.parent_frame(id)
    }
    fn display_transform(&self, id: &str, e: &Entity) -> amper_edit::Transform {
        if self.playing
            && let Some(pose) = self.game.live_frame(id)
        {
            return pose;
        }
        self.base.display_transform(id, e)
    }
    fn authored_view(&self) -> Option<&dyn SceneAdapter> {
        Some(self.base)
    }
    fn authored_scene(&mut self) -> Option<&mut dyn SceneAdapter> {
        Some(self.base)
    }
    fn authored_transform(&self, id: &str) -> Option<amper_edit::Transform> {
        self.base.read(id).map(|row| row.transform)
    }
    fn switched_transform(&self, id: &str) -> io::Result<amper_edit::Transform> {
        self.base.switched_transform(id)
    }
    fn reflected_document(&self) -> Option<&amper_edit::Document> {
        if self.playing {
            None
        } else {
            self.base.reflected_document()
        }
    }
    fn history_identity(&self, id: &str) -> Option<u64> {
        if self.playing {
            self.game.inspected(id)
        } else {
            self.base.history_identity(id)
        }
    }
    fn restore_removed(&mut self, id: &str, row: Entity) -> io::Result<()> {
        self.check_structure()?;
        self.base.restore_removed(id, row)?;
        self.game.removed.remove(id);
        self.game.last_edit = None;
        Ok(())
    }
    fn ids(&self) -> Vec<String> {
        let mut ids = self.base.ids();
        if !self.playing {
            return ids;
        }
        ids.extend(
            self.game
                .runtime_ids()
                .filter(|id| self.base.read(id).is_none()),
        );
        ids
    }
    fn read(&self, id: &str) -> Option<amper_edit::Entity> {
        if self.playing {
            self.game.inspect(id, self.base.read(id))
        } else {
            self.base.read(id)
        }
    }
    fn apply(&mut self, id: &str, entity: amper_edit::Entity) -> std::io::Result<()> {
        // Undo can restore the exact original instead of round-tripping
        // through a lossy inverse. Accept either direction of the conversion.
        let preserved = self
            .base
            .read(id)
            .filter(|old| old.local != entity.local)
            .and_then(|old| {
                let parent = amper_edit::tree::parent(id, |p| self.base.inspect(p).is_some())?;
                let frame = self.base.world_entity(parent)?.transform;
                let (local, world) = if old.local {
                    (old.transform, entity.transform)
                } else {
                    (entity.transform, old.transform)
                };
                (frame.compose(local) == world || world.relative_to(frame) == local)
                    .then(|| self.base.world_transform(id, &entity))
            });
        if self.playing {
            self.game.apply_inspected(self.base, id, entity)?;
        } else {
            self.base.apply(id, entity)?;
        }
        if let Some(pose) = preserved {
            self.game.frame_edits.insert(id.into(), pose);
        }
        Ok(())
    }
    fn check_structure(&self) -> std::io::Result<()> {
        if !self.playing {
            return self.base.check_structure();
        }
        Err(std::io::Error::other(
            "Pause before copying or changing scene structure",
        ))
    }
    fn spawn(&mut self, id: &str, entity: Entity) -> io::Result<()> {
        self.check_structure()?;
        self.base.spawn(id, entity)
    }
    fn remove(&mut self, id: &str) -> io::Result<()> {
        self.check_structure()?;
        self.base.remove(id)?;
        self.game.stage_removal(id);
        Ok(())
    }
    fn replay_changed(&mut self, id: &str, from: &Entity, to: &Entity) -> io::Result<()> {
        if !self.playing {
            return self.base.replay_changed(id, from, to);
        }
        let stale = || io::Error::other(amper_edit::HistoryConflict);
        let mut current = self.read(id).ok_or_else(stale)?;
        // Only patch the fields actually edited. Reject conflicts on those fields.
        fn patch<T: PartialEq + Copy>(live: &mut T, before: T, after: T) -> io::Result<()> {
            if before != after {
                if *live != before {
                    return Err(io::Error::other(amper_edit::HistoryConflict));
                }
                *live = after;
            }
            Ok(())
        }
        let mut expected = from.clone();
        patch(&mut current.local, from.local, to.local)?;
        expected.local = to.local;
        // Treat rotation as one quaternion. Translation and scale have independent axes.
        let a = &from.transform;
        let b = &to.transform;
        let live = &mut current.transform;
        patch(&mut live.rotation, a.rotation, b.rotation)?;
        for k in 0..3 {
            // Mode changes do not edit the live position. It can advance during play.
            if from.local == to.local {
                patch(&mut live.translation[k], a.translation[k], b.translation[k])?;
            }
            patch(&mut live.scale[k], a.scale[k], b.scale[k])?;
        }
        if from.local != to.local {
            live.translation = b.translation;
        }
        expected.transform = to.transform;
        for (component, fields) in &to.components {
            for (name, desired) in fields {
                let previous = expected
                    .components
                    .get_mut(component)
                    .and_then(|c| c.get_mut(name))
                    .ok_or_else(stale)?;
                if previous == desired {
                    continue;
                }
                let live = current
                    .components
                    .get_mut(component)
                    .and_then(|c| c.get_mut(name))
                    .ok_or_else(stale)?;
                if live != previous {
                    return Err(stale());
                }
                *live = desired.clone();
                *previous = desired.clone();
            }
        }
        if expected != *to {
            return Err(stale());
        }
        self.apply(id, current)
    }
    fn render(&self, id: &str) -> Option<RenderDescription> {
        self.base.render(id)
    }
    fn environment(&self) -> Option<amper_edit::Environment> {
        self.base.environment()
    }
    fn asset_revision(&self) -> u64 {
        self.base.asset_revision()
    }
    fn path(&self) -> &Path {
        self.base.path()
    }
    fn encode(&self) -> std::io::Result<Vec<u8>> {
        self.base.encode()
    }
    fn save(&self) -> std::io::Result<Vec<u8>> {
        self.base.save()
    }
}
