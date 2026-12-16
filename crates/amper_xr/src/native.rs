//! OpenXR on a Vulkan wgpu device.
#![allow(unsafe_code)] // Vulkan ownership transfers are confined to this module.
use super::*;
use ash::vk::{self, Handle};
use glam::{Quat, Vec3, Vec4};
use openxr as xr;
use std::sync::{Arc, Mutex};
use wgpu::hal::{self, api::Vulkan};

/// Fallible native XR operation preserving the underlying runtime or graphics error.
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const STEREO: xr::ViewConfigurationType = xr::ViewConfigurationType::PRIMARY_STEREO;
type Session = xr::Session<xr::Vulkan>;

fn pose(p: xr::Posef) -> Mat4 {
    let q = p.orientation;
    let t = p.position;
    Mat4::from_rotation_translation(
        Quat::from_xyzw(q.x, q.y, q.z, q.w),
        Vec3::new(t.x, t.y, t.z),
    )
}
#[allow(clippy::disallowed_methods)] // Runtime optics are outside deterministic rules.
/// Builds an asymmetric eye projection from OpenXR angles in radians with a 5 cm near plane,
/// infinite far plane and zero-to-one depth.
pub fn projection(f: xr::Fovf) -> Mat4 {
    let [l, r, b, t] = [f.angle_left, f.angle_right, f.angle_down, f.angle_up].map(f32::tan);
    // Infinite far plane, WebGPU depth 0..1, near at 5 cm.
    Mat4::from_cols(
        Vec4::X * (2. / (r - l)),
        Vec4::Y * (2. / (t - b)),
        Vec4::new((r + l) / (r - l), (t + b) / (t - b), -1., -1.),
        -0.05 * Vec4::Z,
    )
}
fn can_render(should_render: bool, count: usize, flags: xr::ViewStateFlags) -> bool {
    should_render
        && count == 2
        && flags
            .contains(xr::ViewStateFlags::POSITION_VALID | xr::ViewStateFlags::ORIENTATION_VALID)
}
fn valid(flags: xr::SpaceLocationFlags) -> bool {
    flags.contains(
        xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID,
    )
}

mod actions {
    use super::*;
    use std::collections::BTreeMap;

    /// The OpenXR action type of one game-defined action.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Kind {
        /// An on/off input, reported as `Value::Boolean`.
        Boolean,
        /// An analog input, reported as `Value::Float`.
        Float,
        /// A two-axis input, reported as `Value::Vector2`.
        Vector2,
        /// A tracked pose, reported as `Value::Pose`.
        Pose,
        /// A vibration output; it has no value in the frame.
        Haptic,
    }

    /// One set, with hand-relative components grouped by interaction profile.
    /// Use "left", "right" or "both" for the hand.
    pub struct ActionMap<'a> {
        /// The OpenXR action set name: lowercase letters, digits, `_`, `.` and `-`.
        pub name: &'a str,
        /// Each action's name and kind.
        pub actions: &'a [(&'a str, Kind)],
        /// (profile, action name, hand, component)
        pub bindings: &'a [(&'a str, &'a str, &'a str, &'a str)],
    }

    type Profiles<'a> = BTreeMap<&'a str, Vec<(&'a str, String)>>;

    impl<'a> ActionMap<'a> {
        pub(super) fn profiles(&self) -> Result<Profiles<'a>> {
            let valid_name = |name: &str| {
                !name.is_empty()
                    && name.len() < 64
                    && name.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b)
                    })
            };
            if !valid_name(self.name) || self.actions.is_empty() || self.bindings.is_empty() {
                return Err("invalid or empty XR action map".into());
            }
            let mut kinds = BTreeMap::new();
            for &(name, kind) in self.actions {
                if !valid_name(name) || kinds.insert(name, kind).is_some() {
                    return Err(format!("invalid or duplicate action: {name}").into());
                }
            }
            let mut profiles = Profiles::new();
            for &(profile, name, hand, component) in self.bindings {
                let kind = kinds
                    .get(name)
                    .ok_or_else(|| format!("unknown action: {name}"))?;
                if !matches!(hand, "left" | "right" | "both")
                    || profile.contains('\0')
                    || component.contains('\0')
                    || !component.starts_with(if *kind == Kind::Haptic {
                        "output/"
                    } else {
                        "input/"
                    })
                {
                    return Err(format!("invalid binding for {name}").into());
                }
                for side in ["left", "right"] {
                    if hand == "both" || hand == side {
                        profiles
                            .entry(profile)
                            .or_default()
                            .push((name, format!("/user/hand/{side}/{component}")));
                    }
                }
            }
            Ok(profiles)
        }
    }

    pub(super) fn demo(preset: Preset, passthrough: bool) -> Result<Headset> {
        let mut bindings = vec![];
        for (profile, button) in [
            ("khr/simple_controller", "input/select/click"),
            ("oculus/touch_controller", "input/squeeze/value"),
            ("valve/index_controller", "input/squeeze/value"),
            ("htc/vive_controller", "input/squeeze/click"),
            ("microsoft/motion_controller", "input/squeeze/click"),
        ] {
            bindings.extend([
                (profile, "grab", "both", button),
                (profile, "grip", "both", "input/grip/pose"),
                (profile, "aim", "both", "input/aim/pose"),
            ]);
        }
        Headset::open_with_actions(
            preset,
            passthrough,
            ActionMap {
                name: "gameplay",
                actions: &[
                    ("grab", Kind::Boolean),
                    ("grip", Kind::Pose),
                    ("aim", Kind::Pose),
                ],
                bindings: &bindings,
            },
        )
    }

    enum Action {
        Boolean(xr::Action<bool>),
        Float(xr::Action<f32>),
        Vector2(xr::Action<xr::Vector2f>),
        Pose(xr::Action<xr::Posef>),
        Haptic(xr::Action<xr::Haptic>),
    }

    impl Action {
        fn binding(&self, path: xr::Path) -> xr::Binding<'_> {
            match self {
                Self::Boolean(a) => xr::Binding::new(a, path),
                Self::Float(a) => xr::Binding::new(a, path),
                Self::Vector2(a) => xr::Binding::new(a, path),
                Self::Pose(a) => xr::Binding::new(a, path),
                Self::Haptic(a) => xr::Binding::new(a, path),
            }
        }
    }

    // Keep the action lifecycle independent of Vulkan so it can run against
    // a deterministic controller runtime in headless tests.
    trait Backend {
        type Handle;
        type Base;
        fn create(&self, name: &str, kind: Kind) -> Result<Self::Handle>;
        fn suggest(&self, profile: &str, bindings: &[(&Self::Handle, &str)]) -> Result<bool>;
        fn attach(&mut self, entries: &BTreeMap<String, Self::Handle>) -> Result<()>;
        fn sync(&self) -> Result<()>;
        fn read(
            &self,
            entry: (&str, &Self::Handle),
            side: usize,
            base: &Self::Base,
            time: xr::Time,
        ) -> Result<Option<Value>>;
        fn pulse(&self, action: &Self::Handle, side: usize, amplitude: f32, ms: u32) -> Result<()>;
    }

    struct Inputs<B: Backend> {
        backend: B,
        entries: BTreeMap<String, B::Handle>,
    }

    impl<B: Backend> Inputs<B> {
        fn attach(mut backend: B, map: ActionMap<'_>, profiles: Profiles<'_>) -> Result<Self> {
            let mut entries = BTreeMap::new();
            for &(name, kind) in map.actions {
                entries.insert(name.to_owned(), backend.create(name, kind)?);
            }
            let mut accepted = false;
            for (profile, components) in profiles {
                let bindings = components
                    .iter()
                    .map(|(name, path)| (&entries[*name], path.as_str()))
                    .collect::<Vec<_>>();
                if backend.suggest(profile, &bindings)? {
                    accepted = true;
                } else {
                    eprintln!("OpenXR rejected {profile} bindings {components:?}");
                }
            }
            if !accepted {
                return Err("no supported XR interaction profile".into());
            }
            backend.attach(&entries)?;
            Ok(Self { backend, entries })
        }

        fn frame(
            &self,
            focused: bool,
            base: &B::Base,
            time: xr::Time,
            origin: Mat4,
        ) -> Result<Frame> {
            let mut frame = Frame {
                focused,
                ..Default::default()
            };
            if !focused {
                return Ok(frame);
            }
            self.backend.sync()?;
            for (side, hand) in frame.controllers.iter_mut().enumerate() {
                for (name, action) in &self.entries {
                    if let Some(mut value) = self.backend.read((name, action), side, base, time)? {
                        if let Value::Pose(p) = &mut value {
                            *p = origin * *p;
                        }
                        frame.actions[side].insert(name.clone(), value);
                    }
                }
                if let Some(Value::Pose(grip)) = frame.actions[side].get("grip") {
                    hand.grip = Some(*grip);
                    hand.grab =
                        matches!(frame.actions[side].get("grab"), Some(Value::Boolean(true)));
                }
            }
            Ok(frame)
        }

        fn pulse(&self, name: &str, side: usize, amplitude: f32, ms: u32) -> Result<()> {
            let action = self.entries.get(name).ok_or("unknown haptic action")?;
            if side >= 2 || !(0.0..=1.0).contains(&amplitude) {
                return Err("invalid side or amplitude".into());
            }
            self.backend.pulse(action, side, amplitude, ms)
        }
    }

    struct OpenXr {
        session: Session,
        set: xr::ActionSet,
        paths: [xr::Path; 2],
        spaces: BTreeMap<String, [xr::Space; 2]>,
    }
    impl Backend for OpenXr {
        type Handle = Action;
        type Base = xr::Space;
        fn create(&self, name: &str, kind: Kind) -> Result<Action> {
            let set = &self.set;
            let paths = self.paths;
            Ok(match kind {
                Kind::Boolean => Action::Boolean(set.create_action(name, name, &paths)?),
                Kind::Float => Action::Float(set.create_action(name, name, &paths)?),
                Kind::Vector2 => Action::Vector2(set.create_action(name, name, &paths)?),
                Kind::Pose => Action::Pose(set.create_action(name, name, &paths)?),
                Kind::Haptic => Action::Haptic(set.create_action(name, name, &paths)?),
            })
        }
        fn suggest(&self, profile: &str, components: &[(&Action, &str)]) -> Result<bool> {
            let i = self.session.instance();
            let mut bindings = Vec::new();
            for (action, path) in components {
                bindings.push(action.binding(i.string_to_path(path)?));
            }
            match i.suggest_interaction_profile_bindings(
                i.string_to_path(&format!("/interaction_profiles/{profile}"))?,
                &bindings,
            ) {
                Err(xr::sys::Result::ERROR_PATH_UNSUPPORTED) => Ok(false),
                result => {
                    result?;
                    Ok(true)
                }
            }
        }
        fn attach(&mut self, entries: &BTreeMap<String, Action>) -> Result<()> {
            self.session.attach_action_sets(&[&self.set])?;
            for (name, action) in entries {
                if let Action::Pose(a) = action {
                    let [left, right] = self
                        .paths
                        .map(|path| a.create_space(&self.session, path, xr::Posef::IDENTITY));
                    self.spaces.insert(name.clone(), [left?, right?]);
                }
            }
            Ok(())
        }
        fn sync(&self) -> Result<()> {
            self.session.sync_actions(&[(&self.set).into()])?;
            Ok(())
        }
        fn read(
            &self,
            (name, action): (&str, &Action),
            n: usize,
            base: &xr::Space,
            time: xr::Time,
        ) -> Result<Option<Value>> {
            let s = &self.session;
            let path = self.paths[n];
            Ok(match action {
                Action::Boolean(a) => {
                    let state = a.state(s, path)?;
                    state
                        .is_active
                        .then_some(Value::Boolean(state.current_state))
                }
                Action::Float(a) => {
                    let state = a.state(s, path)?;
                    state.is_active.then_some(Value::Float(state.current_state))
                }
                Action::Vector2(a) => {
                    let state = a.state(s, path)?;
                    let v = state.current_state;
                    state
                        .is_active
                        .then_some(Value::Vector2(Vec2::new(v.x, v.y)))
                }
                Action::Pose(a) if a.is_active(s, path)? => {
                    let p = self.spaces[name][n].locate(base, time)?;
                    valid(p.location_flags).then(|| Value::Pose(pose(p.pose)))
                }
                _ => None,
            })
        }
        fn pulse(&self, action: &Action, side: usize, amplitude: f32, ms: u32) -> Result<()> {
            let Action::Haptic(a) = action else {
                return Err("not a haptic action".into());
            };
            let path = self.paths[side];
            if ms == 0 {
                a.stop_feedback(&self.session, path)?;
            } else {
                let event = xr::HapticVibration::new()
                    .amplitude(amplitude)
                    .duration(xr::Duration::from_nanos(i64::from(ms) * 1_000_000))
                    .frequency(0.);
                a.apply_feedback(&self.session, path, &event)?;
            }
            Ok(())
        }
    }

    pub(super) struct Actions {
        inputs: Inputs<OpenXr>,
        hands: [Option<xr::HandTracker>; 2],
    }
    impl Actions {
        pub(super) fn new(
            i: &xr::Instance,
            s: &Session,
            hands: bool,
            map: ActionMap<'_>,
            profiles: Profiles<'_>,
        ) -> Result<Self> {
            let backend = OpenXr {
                session: s.clone(),
                set: i.create_action_set(map.name, map.name, 0)?,
                paths: [
                    i.string_to_path("/user/hand/left")?,
                    i.string_to_path("/user/hand/right")?,
                ],
                spaces: BTreeMap::new(),
            };
            Ok(Self {
                inputs: Inputs::attach(backend, map, profiles)?,
                hands: [xr::Hand::LEFT, xr::Hand::RIGHT].map(|h| {
                    if hands {
                        s.create_hand_tracker(h).ok()
                    } else {
                        None
                    }
                }),
            })
        }
        pub(super) fn frame(
            &self,
            focused: bool,
            base: &xr::Space,
            time: xr::Time,
            origin: Mat4,
        ) -> Result<Frame> {
            let mut frame = self.inputs.frame(focused, base, time, origin)?;
            if focused {
                for (n, hand) in frame.controllers.iter_mut().enumerate() {
                    if let Some(tracker) = &self.hands[n]
                        && let Some(joints) = base.locate_hand_joints(tracker, time)?
                    {
                        for (dest, j) in hand.joints.iter_mut().zip(joints.iter()) {
                            *dest = valid(j.location_flags).then(|| origin * pose(j.pose));
                        }
                    }
                }
            }
            Ok(frame)
        }
    }
    impl Headset {
        /// Left is 0, right is 1. Zero duration stops an existing pulse.
        pub fn pulse(&self, name: &str, side: usize, amplitude: f32, ms: u32) -> Result<()> {
            self.actions.inputs.pulse(name, side, amplitude, ms)
        }
    }
    #[test]
    fn custom_map_drives_frames_and_feedback() -> Result<()> {
        use std::cell::Cell;
        #[derive(Default)]
        struct Mock {
            attached: bool,
            synced: Cell<u32>,
            output: Cell<Option<(usize, f32, u32)>>,
        }
        impl Backend for Mock {
            type Handle = Kind;
            type Base = ();
            fn create(&self, _: &str, kind: Kind) -> Result<Kind> {
                Ok(kind)
            }
            fn suggest(&self, profile: &str, bindings: &[(&Kind, &str)]) -> Result<bool> {
                assert_eq!(profile, "oculus/touch_controller");
                assert_eq!(bindings.len(), 12);
                assert_eq!(
                    bindings[3],
                    (&Kind::Vector2, "/user/hand/right/input/thumbstick")
                );
                Ok(true)
            }
            fn attach(&mut self, entries: &BTreeMap<String, Kind>) -> Result<()> {
                assert_eq!(entries.len(), 6);
                self.attached = true;
                Ok(())
            }
            fn sync(&self) -> Result<()> {
                assert!(self.attached);
                self.synced.set(self.synced.get() + 1);
                Ok(())
            }
            fn read(
                &self,
                (name, kind): (&str, &Kind),
                side: usize,
                _: &(),
                time: xr::Time,
            ) -> Result<Option<Value>> {
                assert_eq!(time.as_nanos(), 42);
                if side == 0 || self.synced.get() != 1 {
                    return Ok(None);
                }
                Ok(match kind {
                    Kind::Boolean => Some(Value::Boolean(true)),
                    Kind::Float => Some(Value::Float(0.7)),
                    Kind::Vector2 => Some(Value::Vector2(Vec2::Y)),
                    Kind::Pose => Some(Value::Pose(Mat4::from_translation(if name == "aim" {
                        Vec3::X
                    } else {
                        Vec3::Y
                    }))),
                    Kind::Haptic => None,
                })
            }
            fn pulse(&self, kind: &Kind, side: usize, amp: f32, ms: u32) -> Result<()> {
                assert_eq!(*kind, Kind::Haptic);
                self.output.set(Some((side, amp, ms)));
                Ok(())
            }
        }
        let p = "oculus/touch_controller";
        let map = ActionMap {
            name: "play",
            actions: &[
                ("grab", Kind::Boolean),
                ("move", Kind::Vector2),
                ("power", Kind::Float),
                ("aim", Kind::Pose),
                ("grip", Kind::Pose),
                ("buzz", Kind::Haptic),
            ],
            bindings: &[
                (p, "grab", "both", "input/squeeze/value"),
                (p, "move", "both", "input/thumbstick"),
                (p, "power", "both", "input/trigger/value"),
                (p, "aim", "both", "input/aim/pose"),
                (p, "grip", "both", "input/grip/pose"),
                (p, "buzz", "both", "output/haptic"),
            ],
        };
        let profiles = map.profiles()?;
        let inputs = Inputs::attach(Mock::default(), map, profiles)?;
        let frame = |focused| {
            inputs.frame(
                focused,
                &(),
                xr::Time::from_nanos(42),
                Mat4::from_translation(Vec3::Z),
            )
        };
        let f = frame(true)?;
        assert!(f.actions[0].is_empty());
        assert_eq!(f.actions[1]["power"], Value::Float(0.7));
        assert_eq!(f.actions[1]["move"], Value::Vector2(Vec2::Y));
        assert_eq!(
            f.actions[1]["aim"],
            Value::Pose(Mat4::from_translation(Vec3::X + Vec3::Z))
        );
        assert_eq!(
            f.controllers[1].grip,
            Some(Mat4::from_translation(Vec3::Y + Vec3::Z))
        );
        assert!(f.controllers[1].grab);
        inputs.pulse("buzz", 1, 0.4, 50)?;
        assert_eq!(inputs.backend.output.get(), Some((1, 0.4, 50)));
        assert!(frame(false)?.actions[1].is_empty());
        assert_eq!(inputs.backend.synced.get(), 1);
        let lost = frame(true)?;
        assert!(!lost.controllers[1].grab && lost.actions[1].is_empty());
        assert_eq!(inputs.backend.synced.get(), 2);
        Ok(())
    }

    #[test]
    fn profiles_expand_hands_and_keep_components_separate() {
        let map = ActionMap {
            name: "travel",
            actions: &[
                ("move", Kind::Vector2),
                ("power", Kind::Float),
                ("aim", Kind::Pose),
                ("hold", Kind::Pose),
                ("jump", Kind::Boolean),
                ("buzz", Kind::Haptic),
            ],
            bindings: &[
                (
                    "oculus/touch_controller",
                    "move",
                    "left",
                    "input/thumbstick",
                ),
                (
                    "oculus/touch_controller",
                    "power",
                    "right",
                    "input/trigger/value",
                ),
                ("oculus/touch_controller", "aim", "both", "input/aim/pose"),
                ("oculus/touch_controller", "hold", "both", "input/grip/pose"),
                (
                    "khr/simple_controller",
                    "jump",
                    "left",
                    "input/select/click",
                ),
                ("khr/simple_controller", "buzz", "both", "output/haptic"),
            ],
        };
        let profiles = map.profiles().unwrap();
        let touch = &profiles["oculus/touch_controller"];
        assert_eq!(touch.len(), 6);
        assert_eq!(touch[0].1, "/user/hand/left/input/thumbstick");
        assert_eq!(touch[1].1, "/user/hand/right/input/trigger/value");
        assert_eq!(touch[2].1, "/user/hand/left/input/aim/pose");
        assert_eq!(touch[5].1, "/user/hand/right/input/grip/pose");
        assert_eq!(
            profiles["khr/simple_controller"][2].1,
            "/user/hand/right/output/haptic"
        );
    }
}
use actions::Actions;
pub use actions::{ActionMap, Kind};

#[allow(clippy::missing_transmute_annotations)]
fn gpu(i: &xr::Instance, system: xr::SystemId) -> Result<(wgpu::Device, wgpu::Queue)> {
    let req = i.graphics_requirements::<xr::Vulkan>(system)?;
    let version = vk::API_VERSION_1_2;
    if req.min_api_version_supported > xr::Version::new(1, 2, 0) {
        return Err("XR requires newer Vulkan".into());
    }
    // XR_KHR_vulkan_enable2 adds runtime-specific extensions. Pass wgpu's own
    // requirements unchanged and transfer instance and device ownership once.
    unsafe {
        let entry = ash::Entry::load()?;
        let proc = entry.static_fn().get_instance_proc_addr;
        let flags = wgpu::InstanceFlags::empty();
        let extensions = hal::vulkan::Instance::desired_extensions(&entry, version, flags)?;
        let names: Vec<_> = extensions.iter().map(|s| s.as_ptr()).collect();
        let app = vk::ApplicationInfo::default().api_version(version);
        let ci = vk::InstanceCreateInfo::default()
            .application_info(&app)
            .enabled_extension_names(&names);
        let raw = i
            .create_vulkan_instance(
                system,
                std::mem::transmute(proc),
                (&ci as *const vk::InstanceCreateInfo).cast(),
            )?
            .map_err(vk::Result::from_raw)?;
        let instance = ash::Instance::load(entry.static_fn(), vk::Instance::from_raw(raw as _));
        let vk_instance = instance.clone();
        let hal_instance = hal::vulkan::Instance::from_raw(
            entry,
            instance,
            version,
            0,
            None,
            extensions,
            flags,
            Default::default(),
            false,
            None,
        )?;
        let physical = i.vulkan_graphics_device(system, raw)?;
        let pd = vk::PhysicalDevice::from_raw(physical as _);
        let family = vk_instance
            .get_physical_device_queue_family_properties(pd)
            .iter()
            .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            .ok_or("missing graphics queue")? as u32;
        let adapter = hal_instance
            .expose_adapter(pd)
            .ok_or("unsupported headset GPU")?;
        let mut desc = wgpu::DeviceDescriptor::default();
        if adapter.features.contains(wgpu::Features::MULTIVIEW)
            && adapter.capabilities.limits.max_multiview_view_count >= 2
        {
            desc.required_features = wgpu::Features::MULTIVIEW;
            desc.required_limits.max_multiview_view_count = 2;
        }
        let a = &adapter.adapter;
        let features = desc.required_features;
        let extensions = a.required_device_extensions(features);
        let names: Vec<_> = extensions.iter().map(|s| s.as_ptr()).collect();
        let mut enabled = a.physical_device_features(&extensions, features);
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&[1.])];
        let info = enabled.add_to_device_create(
            vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&names),
        );
        let device = i
            .create_vulkan_device(
                system,
                std::mem::transmute(proc),
                physical,
                (&info as *const vk::DeviceCreateInfo).cast(),
            )?
            .map_err(vk::Result::from_raw)?;
        let raw = ash::Device::load(vk_instance.fp_v1_0(), vk::Device::from_raw(device as _));
        let open = a.device_from_raw(
            raw,
            None,
            &extensions,
            features,
            &desc.required_limits,
            &desc.memory_hints,
            family,
            0,
        )?;
        let instance = wgpu::Instance::from_hal::<Vulkan>(hal_instance);
        let adapter = instance.create_adapter_from_hal::<Vulkan>(adapter);
        Ok(adapter.create_device_from_hal::<Vulkan>(open, &desc)?)
    }
}
fn connect(
    device: &wgpu::Device,
    i: &xr::Instance,
    system: xr::SystemId,
) -> Result<(Session, xr::FrameWaiter, xr::FrameStream<xr::Vulkan>)> {
    // The device outlives the session. Only use handles from this same Vulkan backend.
    unsafe {
        let d = device.as_hal::<Vulkan>().ok_or("OpenXR requires Vulkan")?;
        let instance = d.shared_instance().raw_instance().handle().as_raw() as _;
        let physical_device = i.vulkan_graphics_device(system, instance)?;
        if physical_device != d.raw_physical_device().as_raw() as _ {
            return Err("select the headset GPU".into());
        }
        Ok(i.create_session::<xr::Vulkan>(
            system,
            &xr::vulkan::SessionCreateInfo {
                instance,
                physical_device,
                device: d.raw_device().handle().as_raw() as _,
                queue_family_index: d.queue_family_index(),
                queue_index: d.queue_index(),
            },
        )?)
    }
}
type Chain = Arc<Mutex<xr::Swapchain<xr::Vulkan>>>;
fn import(
    device: &wgpu::Device,
    chain: Chain,
    image: u64,
    size: wgpu::Extent3d,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    let desc = wgpu::TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    };
    // The callback keeps the runtime's swapchain alive through deferred GPU destruction.
    // OpenXR owns both the image and memory. Presentation leaves COLOR_ATTACHMENT_OPTIMAL.
    unsafe {
        let raw = device.as_hal::<Vulkan>().unwrap().texture_from_raw(
            vk::Image::from_raw(image),
            &hal::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: desc.dimension,
                format,
                usage: wgpu::TextureUses::COLOR_TARGET,
                memory_flags: hal::MemoryFlags::empty(),
                view_formats: vec![],
            },
            Some(Box::new(move || drop(chain))),
            hal::vulkan::TextureMemory::External,
        );
        device.create_texture_from_hal::<Vulkan>(raw, &desc, wgpu::TextureUses::UNINITIALIZED)
    }
}

/// Game callbacks for XR updates, recentering and rendering.
pub trait Scene {
    /// A valid change has already been applied to the origin.
    fn recentered(&mut self, _time: xr::Time, _previous_from_new: Option<Mat4>) {}
    /// Return a two-layer depth attachment matching the headset resolution.
    fn depth(&self) -> Option<&StereoTarget> {
        None
    }
    /// Called even on skipped frames and loss of focus.
    fn update(&mut self, frame: &Frame, queue: &wgpu::Queue);
    /// Encodes scene geometry for both views in multiview mode or the indexed eye otherwise. The
    /// first eye is zero for multiview.
    fn draw(&self, pass: &mut wgpu::RenderPass<'_>, first_eye: u32);
}
#[derive(Default, PartialEq, Debug)]
/// Session lifecycle outcome of a headset tick.
pub enum Status {
    #[default]
    /// The session is waiting for a running state and produced no frame.
    Idle,
    /// A frame was processed, possibly without drawing.
    Running,
    /// The runtime has requested shutdown or lost the session. Stop ticking this headset.
    Exit,
}

#[derive(Default)]
struct Lifecycle {
    running: bool,
    focused: bool,
}
#[derive(Debug, PartialEq)]
enum Transition {
    Begin,
    End,
    Exit,
    Blur,
    None,
}
impl Lifecycle {
    fn change(&mut self, state: xr::SessionState) -> Transition {
        use xr::SessionState as S;
        let lost = self.focused && state != S::FOCUSED;
        self.focused = state == S::FOCUSED;
        match state {
            S::READY if !self.running => {
                self.running = true;
                Transition::Begin
            }
            S::STOPPING if self.running => {
                self.running = false;
                Transition::End
            }
            S::LOSS_PENDING | S::EXITING => {
                self.running = false;
                Transition::Exit
            }
            _ if lost => Transition::Blur,
            _ => Transition::None,
        }
    }
}

// One frame transaction. Even tracking and image errors must end a begun frame.
trait Runtime<C> {
    type Views;
    fn wait_begin(&mut self) -> Result<(xr::Time, bool)>;
    fn locate(
        &mut self,
        scene: &mut C,
        time: xr::Time,
        render: bool,
    ) -> Result<Option<Self::Views>>;
    fn acquire_wait(&mut self) -> Result<u32>;
    fn submit_release(&mut self, scene: &C, index: u32) -> Result<()>;
    fn end(&mut self, time: xr::Time, views: Option<Self::Views>) -> Result<()>;
}
fn drive<C>(rt: &mut impl Runtime<C>, scene: &mut C) -> Result<()> {
    let (time, render) = rt.wait_begin()?;
    let result = rt.locate(scene, time, render).and_then(|views| {
        if views.is_some() {
            let index = rt.acquire_wait()?;
            rt.submit_release(scene, index)?;
        }
        Ok(views)
    });
    match result {
        Ok(views) => rt.end(time, views),
        Err(error) => {
            rt.end(time, None)?;
            Err(error)
        }
    }
}

/// Owns the OpenXR session, input actions and stereo swapchain. Drive it with [`Headset::tick`].
pub struct Headset {
    failed: bool,
    images: Vec<StereoTarget>,
    format: wgpu::TextureFormat,
    size: wgpu::Extent3d,
    chain: Chain,
    actions: Actions,
    base: xr::Space,
    head: xr::Space,
    session: Session,
    waiter: xr::FrameWaiter,
    stream: xr::FrameStream<xr::Vulkan>,
    instance: xr::Instance,
    mode: xr::EnvironmentBlendMode,
    lifecycle: Lifecycle,
    queue: wgpu::Queue,
    device: wgpu::Device,
    /// Tracking-to-world mapping adjusted for valid reference space changes.
    pub origin: XrOrigin,
    reference: xr::ReferenceSpaceType,
    pending: std::collections::VecDeque<(xr::Time, Option<Mat4>)>,
}
impl Headset {
    /// Whether the runtime uses floor-relative stage space.
    pub fn floor_relative(&self) -> bool {
        self.reference == xr::ReferenceSpaceType::STAGE
    }
    /// Opens a stereo session with built-in grab actions. Passthrough requires alpha blending,
    /// otherwise the runtime must support opaque blending.
    ///
    /// # Errors
    /// Fails if runtime loading, stereo or blend support, graphics setup or session
    /// initialization fails.
    pub fn open(preset: Preset, passthrough: bool) -> Result<Self> {
        actions::demo(preset, passthrough)
    }
    /// Open the headset with the game's own action set in place of the grab demo's.
    pub fn open_with_actions(
        preset: Preset,
        passthrough: bool,
        map: ActionMap<'_>,
    ) -> Result<Self> {
        let profiles = map.profiles()?;
        // Load the platform's installed OpenXR loader.
        let entry = unsafe { xr::Entry::load(&())? };
        let available = entry.enumerate_extensions()?;
        let mut ext = xr::ExtensionSet::default();
        ext.khr_vulkan_enable2 = true;
        ext.ext_hand_tracking = available.ext_hand_tracking;
        let instance = entry.create_instance(
            &xr::ApplicationInfo {
                application_name: "Amper",
                engine_name: "Amper",
                api_version: xr::Version::new(1, 0, 0),
                ..Default::default()
            },
            &ext,
            &[],
            &(),
        )?;
        let system = instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)?;
        let mode = if passthrough {
            xr::EnvironmentBlendMode::ALPHA_BLEND
        } else {
            xr::EnvironmentBlendMode::OPAQUE
        };
        if !instance
            .enumerate_environment_blend_modes(system, STEREO)?
            .contains(&mode)
        {
            return Err("requested XR blend mode unsupported".into());
        }
        let views = instance.enumerate_view_configuration_views(system, STEREO)?;
        if views.len() != 2 {
            return Err("expected stereo headset".into());
        }
        let size = wgpu::Extent3d {
            width: preset.size(
                views
                    .iter()
                    .map(|v| v.recommended_image_rect_width)
                    .min()
                    .unwrap(),
            ),
            height: preset.size(
                views
                    .iter()
                    .map(|v| v.recommended_image_rect_height)
                    .min()
                    .unwrap(),
            ),
            depth_or_array_layers: 2,
        };
        let (device, queue) = gpu(&instance, system)?;
        let (session, waiter, stream) = connect(&device, &instance, system)?;
        let space = |kind| session.create_reference_space(kind, xr::Posef::IDENTITY);
        let head = space(xr::ReferenceSpaceType::VIEW)?;
        let reference = if session
            .enumerate_reference_spaces()?
            .contains(&xr::ReferenceSpaceType::STAGE)
        {
            xr::ReferenceSpaceType::STAGE
        } else {
            xr::ReferenceSpaceType::LOCAL
        };
        let base = space(reference)?;
        let actions = Actions::new(
            &instance,
            &session,
            ext.ext_hand_tracking && instance.supports_hand_tracking(system)?,
            map,
            profiles,
        )?;
        let formats = session.enumerate_swapchain_formats()?;
        let (raw, format) = [
            (
                vk::Format::R8G8B8A8_SRGB,
                wgpu::TextureFormat::Rgba8UnormSrgb,
            ),
            (
                vk::Format::B8G8R8A8_SRGB,
                wgpu::TextureFormat::Bgra8UnormSrgb,
            ),
        ]
        .into_iter()
        .find(|(f, _)| formats.contains(&(f.as_raw() as u32)))
        .ok_or("no sRGB swapchain")?;
        let chain = session.create_swapchain(&xr::SwapchainCreateInfo {
            create_flags: xr::SwapchainCreateFlags::EMPTY,
            usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
            format: raw.as_raw() as _,
            sample_count: 1,
            width: size.width,
            height: size.height,
            face_count: 1,
            array_size: 2,
            mip_count: 1,
        })?;
        let handles = chain.enumerate_images()?;
        if handles.is_empty() {
            return Err("empty swapchain".into());
        }
        let chain = Arc::new(Mutex::new(chain));
        let images = handles
            .into_iter()
            .map(|image| {
                StereoTarget::new(
                    &device,
                    &import(&device, chain.clone(), image, size, format),
                )
            })
            .collect();
        Ok(Self {
            images,
            format,
            size,
            failed: false,
            chain,
            actions,
            base,
            head,
            session,
            waiter,
            stream,
            instance,
            mode,
            lifecycle: Default::default(),
            queue,
            device,
            origin: XrOrigin::default(),
            reference,
            pending: Default::default(),
        })
    }
    /// Vulkan-backed device for building pipelines and attachments compatible with the headset.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    /// Swapchain color format required by the scene's render pipelines.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }
    /// Per-eye pixel dimensions and array depth for matching stereo attachments.
    pub fn size(&self) -> wgpu::Extent3d {
        self.size
    }
    /// Asks the runtime to begin ending this session.
    ///
    /// # Errors
    /// Propagates the runtime's refusal or session error.
    pub fn request_exit(&self) -> Result<()> {
        Ok(self.session.request_exit()?)
    }
    /// On error drop the headset before opening another session.
    pub fn tick(&mut self, scene: &mut impl Scene) -> Result<Status> {
        if self.failed {
            return Err("Drop the failed headset and open a fresh session".into());
        }
        let mut buf = xr::EventDataBuffer::new();
        for _ in 0..128 {
            let Some(event) = self.instance.poll_event(&mut buf)? else {
                break;
            };

            match event {
                xr::Event::InstanceLossPending(_) => {
                    scene.update(&Frame::default(), &self.queue);
                    return Ok(Status::Exit);
                }
                xr::Event::ReferenceSpaceChangePending(e)
                    if e.reference_space_type() == self.reference =>
                {
                    self.pending.push_back((
                        e.change_time(),
                        e.pose_valid().then(|| pose(e.pose_in_previous_space())),
                    ));
                }
                xr::Event::SessionStateChanged(change) => {
                    match self.lifecycle.change(change.state()) {
                        Transition::Begin => {
                            self.session.begin(STEREO)?;
                        }
                        Transition::Blur => scene.update(&Frame::default(), &self.queue),
                        Transition::End => {
                            self.session.end()?;
                            scene.update(&Frame::default(), &self.queue);
                        }
                        Transition::Exit => {
                            scene.update(&Frame::default(), &self.queue);
                            return Ok(Status::Exit);
                        }
                        Transition::None => {}
                    }
                }
                _ => {}
            }
        }
        if !self.lifecycle.running {
            return Ok(Status::Idle);
        }
        // A failed wait may leave an acquired image outstanding. OpenXR forbids
        // releasing it without a successful wait. Never reuse this swapchain.
        self.failed = true;
        drive(self, scene)?;
        self.failed = false;
        Ok(Status::Running)
    }
}
impl<C: Scene> Runtime<C> for Headset {
    type Views = Vec<xr::View>;
    fn wait_begin(&mut self) -> Result<(xr::Time, bool)> {
        let state = self.waiter.wait()?;
        self.stream.begin()?;
        Ok((state.predicted_display_time, state.should_render))
    }
    fn end(&mut self, time: xr::Time, views: Option<Self::Views>) -> Result<()> {
        let Some(views) = views else {
            self.stream.end(time, self.mode, &[])?;
            return Ok(());
        };
        let chain = self.chain.lock().unwrap();
        let rect = xr::Rect2Di {
            offset: xr::Offset2Di { x: 0, y: 0 },
            extent: xr::Extent2Di {
                width: self.size.width as _,
                height: self.size.height as _,
            },
        };
        let layers = [0, 1].map(|n| {
            xr::CompositionLayerProjectionView::new()
                .pose(views[n].pose)
                .fov(views[n].fov)
                .sub_image(
                    xr::SwapchainSubImage::new()
                        .swapchain(&chain)
                        .image_array_index(n as _)
                        .image_rect(rect),
                )
        });
        let flags = if self.mode == xr::EnvironmentBlendMode::ALPHA_BLEND {
            xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA
        } else {
            xr::CompositionLayerFlags::EMPTY
        };
        self.stream.end(
            time,
            self.mode,
            &[&xr::CompositionLayerProjection::new()
                .layer_flags(flags)
                .space(&self.base)
                .views(&layers)],
        )?;
        Ok(())
    }
    fn locate(
        &mut self,
        scene: &mut C,
        time: xr::Time,
        should_render: bool,
    ) -> Result<Option<Self::Views>> {
        for _ in 0..self.pending.len() {
            let Some((at, delta)) = self
                .pending
                .pop_front_if(|(at, _)| at.as_nanos() <= time.as_nanos())
            else {
                break;
            };
            if let Some(transform) = delta {
                self.origin.0 *= transform;
            } else {
                scene.update(&Frame::default(), &self.queue);
            }
            scene.recentered(at, delta);
        }
        let origin = self.origin.0;
        let mut frame = self
            .actions
            .frame(self.lifecycle.focused, &self.base, time, origin)?;
        let head = self.head.locate(&self.base, time)?;
        frame.camera.head = valid(head.location_flags).then(|| origin * pose(head.pose));
        let (flags, views) = self.session.locate_views(STEREO, time, &self.base)?;
        if !can_render(should_render, views.len(), flags) {
            scene.update(&frame, &self.queue);
            return Ok(None);
        }
        frame.renderable = true;
        frame.camera.clip_from_world =
            [0, 1].map(|n| projection(views[n].fov) * (origin * pose(views[n].pose)).inverse());
        scene.update(&frame, &self.queue);
        Ok(Some(views))
    }
    fn acquire_wait(&mut self) -> Result<u32> {
        let mut chain = self.chain.lock().unwrap();
        let index = chain.acquire_image()?;
        // openxr 0.23's wait_image maps positive TIMEOUT_EXPIRED to Ok.
        // Pair the raw wait and release so the wrapper's waited bit stays clear.
        let wait = xr::sys::SwapchainImageWaitInfo {
            ty: xr::sys::SwapchainImageWaitInfo::TYPE,
            next: std::ptr::null(),
            timeout: xr::Duration::from_nanos(1_000_000_000),
        };
        // Exclusive access to the headset spans acquire, GPU submission and release.
        let fp = chain.instance().fp();
        let status = unsafe { (fp.wait_swapchain_image)(chain.as_raw(), &wait) };
        if status != xr::sys::Result::SUCCESS {
            return Err(status.into());
        }
        Ok(index)
    }
    fn submit_release(&mut self, scene: &C, index: u32) -> Result<()> {
        let chain = self.chain.lock().unwrap();
        let fp = chain.instance().fp();
        let clear = if self.mode == xr::EnvironmentBlendMode::ALPHA_BLEND {
            wgpu::Color::TRANSPARENT
        } else {
            wgpu::Color::BLACK
        };
        self.queue.submit([self.images[index as usize].encode(
            &self.device,
            clear,
            scene.depth(),
            |pass, n| scene.draw(pass, n),
        )]);
        // OpenXR permits null release info when no extensions are chained.
        let status = unsafe { (fp.release_swapchain_image)(chain.as_raw(), std::ptr::null()) };
        if status != xr::sys::Result::SUCCESS {
            return Err(status.into());
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn mock_session() {
        use xr::SessionState as S;
        let mut life = Lifecycle::default();
        assert_eq!(life.change(S::READY), Transition::Begin);
        assert_eq!(life.change(S::FOCUSED), Transition::None);
        assert_eq!(life.change(S::VISIBLE), Transition::Blur);
        assert_eq!(life.change(S::FOCUSED), Transition::None);
        assert_eq!(life.change(S::STOPPING), Transition::End);
        assert!(!life.running);
        assert_eq!(life.change(S::READY), Transition::Begin);
        assert_eq!(life.change(S::LOSS_PENDING), Transition::Exit);
    }
    #[test]
    fn mock_runtime_pairs_frames_and_images() {
        #[derive(Default)]
        struct Mock {
            render: bool,
            fail: bool,
            log: Vec<&'static str>,
        }
        impl Runtime<()> for Mock {
            type Views = ();
            fn wait_begin(&mut self) -> Result<(xr::Time, bool)> {
                self.log.push("begin");
                Ok((xr::Time::from_nanos(77), self.render))
            }
            fn locate(&mut self, _: &mut (), time: xr::Time, render: bool) -> Result<Option<()>> {
                assert_eq!(time.as_nanos(), 77);
                Ok(render.then_some(()))
            }
            fn acquire_wait(&mut self) -> Result<u32> {
                self.log.push("acquire");
                if self.fail {
                    return Err("timeout".into());
                }
                Ok(2)
            }
            fn submit_release(&mut self, _: &(), index: u32) -> Result<()> {
                assert_eq!(index, 2);
                self.log.push("release");
                Ok(())
            }
            fn end(&mut self, time: xr::Time, views: Option<()>) -> Result<()> {
                assert_eq!(time.as_nanos(), 77);
                self.log
                    .push(if views.is_some() { "project" } else { "empty" });
                Ok(())
            }
        }
        let mut rt = Mock::default();
        drive(&mut rt, &mut ()).unwrap();
        rt.render = true;
        drive(&mut rt, &mut ()).unwrap();
        rt.fail = true;
        assert!(drive(&mut rt, &mut ()).is_err());
        assert_eq!(
            rt.log,
            [
                "begin", "empty", "begin", "acquire", "release", "project", "begin", "acquire",
                "empty"
            ]
        );
    }
    use super::*;
    #[test]
    fn mock_compositor_skips_incomplete_frames() {
        let valid = xr::ViewStateFlags::POSITION_VALID | xr::ViewStateFlags::ORIENTATION_VALID;
        assert!(can_render(true, 2, valid));
        assert!(!can_render(false, 2, valid));
        assert!(!can_render(true, 1, valid));
        assert!(!can_render(true, 2, xr::ViewStateFlags::ORIENTATION_VALID));
    }
    #[test]
    fn asymmetric_fov_maps_near_corners_to_clip_edges() {
        let m = projection(xr::Fovf {
            angle_left: -0.6,
            angle_right: 0.8,
            angle_down: -0.7,
            angle_up: 0.9,
        });
        let p = m.project_point3(Vec3::new(-0.03420684, 0.06300791, -0.05));
        assert!(p.distance(Vec3::new(-1., 1., 0.)) < 0.00001);
    }
}

#[test]
fn rejects_unknown_binding_before_loading_runtime() {
    let map = ActionMap {
        name: "travel",
        actions: &[("move", Kind::Vector2)],
        bindings: &[(
            "oculus/touch_controller",
            "missing",
            "left",
            "input/thumbstick",
        )],
    };
    assert_eq!(
        Headset::open_with_actions(Preset::Medium, false, map)
            .err()
            .unwrap()
            .to_string(),
        "unknown action: missing"
    );
}
