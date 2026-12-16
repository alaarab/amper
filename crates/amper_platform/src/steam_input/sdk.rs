use super::{ActionApi, ActionKind};
use std::{ffi::CStr, path::Path, sync::Arc};
use steamworks::{Input, sys};

impl ActionApi for Input {
    fn run_frame(&self) {
        self.run_frame();
    }

    fn controllers(&self) -> impl Iterator<Item = u64> {
        let mut controllers = [0; sys::STEAM_INPUT_MAX_COUNT as usize];
        let count = self.get_connected_controllers_slice(&mut controllers);
        controllers
            .into_iter()
            .take(count)
            .filter(|&handle| handle != 0)
    }

    fn set_handle(&self, name: &str) -> u64 {
        self.get_action_set_handle(name)
    }

    fn action_handle(&self, name: &str, kind: ActionKind) -> u64 {
        match kind {
            ActionKind::Button => self.get_digital_action_handle(name),
            ActionKind::Axis1 | ActionKind::Axis2 => self.get_analog_action_handle(name),
        }
    }

    fn activate(&self, controller: u64, set: u64) {
        self.activate_action_set_handle(controller, set);
    }

    fn sample(&self, controller: u64, action: u64, kind: ActionKind) -> Option<[f32; 2]> {
        match kind {
            ActionKind::Button => {
                let data = self.get_digital_action_data(controller, action);
                data.bActive.then_some([f32::from(data.bState), 0.0])
            }
            ActionKind::Axis1 | ActionKind::Axis2 => {
                let data = self.get_analog_action_data(controller, action);
                // Steam stick coordinates are y-up; amper action axes are y-down.
                let y = if kind == ActionKind::Axis2 {
                    -data.y
                } else {
                    0.0
                };
                data.bActive.then_some([data.x, y])
            }
        }
    }

    #[allow(unsafe_code)]
    fn origin(&self, controller: u64, set: u64, action: u64, kind: ActionKind) -> Option<u32> {
        let mut origins = [0_u32; sys::STEAM_INPUT_MAX_ORIGINS as usize];
        // SAFETY: The live Input keeps this SDK interface initialized. The buffer
        // has the SDK's required size and alignment. Read numeric origins because
        // newer Steam clients can return values beyond the Rust enum.
        let count = unsafe {
            let input = sys::SteamAPI_SteamInput_v006();
            let out = origins.as_mut_ptr().cast();
            match kind {
                ActionKind::Button => sys::SteamAPI_ISteamInput_GetDigitalActionOrigins(
                    input, controller, set, action, out,
                ),
                ActionKind::Axis1 | ActionKind::Axis2 => {
                    sys::SteamAPI_ISteamInput_GetAnalogActionOrigins(
                        input, controller, set, action, out,
                    )
                }
            }
        };
        origins
            .into_iter()
            .take(count.max(0) as usize)
            .find(|&origin| origin != 0)
    }

    #[allow(unsafe_code)]
    fn glyph_path(&self, origin: u32) -> Option<Arc<Path>> {
        if origin >= sys::EInputActionOrigin::k_EInputActionOrigin_Count as u32 {
            return None;
        }
        // SAFETY: The SDK enum defines every value from zero up to Count. The
        // live Input keeps the interface valid and the SDK owns the C string.
        let path = unsafe {
            let path = sys::SteamAPI_ISteamInput_GetGlyphPNGForActionOrigin(
                sys::SteamAPI_SteamInput_v006(),
                std::mem::transmute::<u32, sys::EInputActionOrigin>(origin),
                sys::ESteamInputGlyphSize::k_ESteamInputGlyphSize_Medium,
                0,
            );
            if path.is_null() {
                return None;
            }
            CStr::from_ptr(path).to_str().ok()?
        };
        (!path.is_empty()).then(|| Arc::from(Path::new(path)))
    }
}
