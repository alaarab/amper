use amper_input::{ActionKind, GamepadActionFrame, GamepadActionSet, PlatformGlyph};
use std::{collections::BTreeMap, path::Path, sync::Arc};

mod sdk;

pub(super) trait ActionApi {
    fn run_frame(&self);
    fn controllers(&self) -> impl Iterator<Item = u64>;
    fn set_handle(&self, name: &str) -> u64;
    fn action_handle(&self, name: &str, kind: ActionKind) -> u64;
    fn activate(&self, controller: u64, set: u64);
    fn sample(&self, controller: u64, action: u64, kind: ActionKind) -> Option<[f32; 2]>;
    fn origin(&self, controller: u64, set: u64, action: u64, kind: ActionKind) -> Option<u32>;
    fn glyph_path(&self, origin: u32) -> Option<Arc<Path>>;
}

#[derive(Default)]
pub(super) struct ActionMapping {
    controller: Option<u64>,
    active_set: Option<u64>,
    held: Vec<(u64, u64)>,
    sampled_held: Vec<(u64, u64)>,
    sets: BTreeMap<String, u64>,
    digital: BTreeMap<String, u64>,
    analog: BTreeMap<String, u64>,
    glyph_paths: BTreeMap<u32, Option<Arc<Path>>>,
}

impl ActionMapping {
    pub(super) fn poll(
        &mut self,
        api: &impl ActionApi,
        set: Option<GamepadActionSet<'_>>,
        frame: &mut GamepadActionFrame,
    ) -> bool {
        api.run_frame();
        let Some(set) = set else { return false };
        let Some(set_handle) = handle(&mut self.sets, set.name(), |name| api.set_handle(name))
        else {
            return false;
        };

        let mut controllers = [0; steamworks::sys::STEAM_INPUT_MAX_COUNT as usize];
        let mut count = 0;
        for (slot, id) in controllers.iter_mut().zip(api.controllers()) {
            *slot = id;
            count += 1;
        }
        let controllers = &controllers[..count];
        let Some(&first) = controllers.first() else {
            self.controller = None;
            self.active_set = None;
            self.held.clear();
            return false;
        };
        for &id in controllers {
            api.activate(id, set_handle);
        }

        let set_changed = self.active_set.is_some_and(|old| old != set_handle);
        self.active_set = Some(set_handle);
        let mut controller = self
            .controller
            .filter(|id| controllers.contains(id))
            .unwrap_or(first);
        self.sampled_held.clear();
        let mut pressed = None;
        for (_, name, kind) in set
            .actions()
            .filter(|&(_, _, kind)| kind == ActionKind::Button)
        {
            let Some(action) = handle(&mut self.digital, name, |name| {
                api.action_handle(name, kind)
            }) else {
                continue;
            };
            for &id in controllers {
                if api
                    .sample(id, action, kind)
                    .is_some_and(|value| value[0] != 0.0)
                {
                    self.sampled_held.push((id, action));
                    if !set_changed && !self.held.contains(&(id, action)) {
                        pressed = pressed.filter(|&old| old == controller).or(Some(id));
                    }
                }
            }
        }
        std::mem::swap(&mut self.held, &mut self.sampled_held);
        if let Some(id) = pressed {
            controller = id;
        }
        self.controller = Some(controller);
        frame.set_controller(controller);

        let mut mapped = false;
        for (id, name, kind) in set.actions() {
            let cache = if kind == ActionKind::Button {
                &mut self.digital
            } else {
                &mut self.analog
            };
            let Some(action) = handle(cache, name, |name| api.action_handle(name, kind)) else {
                continue;
            };
            mapped = true;
            let value = if kind == ActionKind::Button {
                [f32::from(self.held.contains(&(controller, action))), 0.0]
            } else {
                api.sample(controller, action, kind).unwrap_or_default()
            };
            let glyph = api
                .origin(controller, set_handle, action, kind)
                .map(|origin| PlatformGlyph {
                    origin,
                    path: self
                        .glyph_paths
                        .entry(origin)
                        .or_insert_with(|| api.glyph_path(origin))
                        .clone(),
                });
            frame.set(id, value, glyph);
        }
        mapped
    }
}

fn handle(
    cache: &mut BTreeMap<String, u64>,
    name: &str,
    lookup: impl FnOnce(&str) -> u64,
) -> Option<u64> {
    if let Some(&handle) = cache.get(name) {
        return Some(handle);
    }
    if name.contains('\0') {
        return None;
    }
    let handle = lookup(name);
    // The Steam client's configuration can become ready after initialization.
    if handle == 0 {
        return None;
    }
    cache.insert(name.to_owned(), handle);
    Some(handle)
}

#[cfg(test)]
mod tests;
