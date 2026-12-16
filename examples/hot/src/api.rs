//! Synchronous v2 ABI. Only numeric handles and copied values survive a call.
#![allow(dead_code)]
use std::ffi::c_void;
pub type Id = u64;
pub type V = [f32; 3];
#[repr(C)]
pub struct Api {
    pub context: *mut c_void,
    pub call: unsafe extern "C" fn(*mut c_void, u32, *mut Packet) -> bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Packet {
    pub entity: Id,
    pub key: Id,
    pub version: u32,
    pub len: u32,
    pub a: V,
    pub b: V,
    pub value: f32,
    pub data: [u8; 256],
}
pub const REGISTER: u32 = 1;
pub const ADD: u32 = 2;
pub const SET: u32 = 3;
pub const GET: u32 = 4;
pub const REMOVE: u32 = 5;
pub const NEXT: u32 = 6;
pub const SPAWN: u32 = 7;
pub const DESPAWN: u32 = 8;
pub const PREFAB: u32 = 9;
pub const INSTANCE: u32 = 10;
pub const POSITION: u32 = 11;
pub const BODY: u32 = 12;
pub const FORCE: u32 = 13;
pub const MOVE: u32 = 14;
pub const RAY: u32 = 15;
pub const ACTION: u32 = 16;
pub const PLAY: u32 = 17;
pub const BLEND: u32 = 18;
pub const PARAM: u32 = 19;
pub const SOUND: u32 = 20;
pub const SEND: u32 = 21;
pub const RECEIVE: u32 = 22;
pub const VISUAL: u32 = 23;
pub const VALID: u32 = 24;
pub const TELEPORT: u32 = 25;
pub const CLIP: u32 = 26;
pub const SCENE: u32 = 27;
/// Append an entity to the template, retaining its offset from the root.
pub const PREFAB_MEMBER: u32 = 28;
/// Resolve the zero-based member index of an instance root.
pub const MEMBER: u32 = 29;
/// Label a component byte. Entity carries its offset, key the registered type.
pub const FIELD: u32 = 30;
/// Rotate (XYZ radians in a) and scale (b) member offsets around the root.
pub const GROUP_OFFSETS: u32 = 31;
pub const FIXED: u32 = 0;
pub const DYNAMIC: u32 = 1;
pub const CHARACTER: u32 = 2;
pub const RATE: Id = 1;
pub const WEIGHT: Id = 2;
pub fn request(entity: Id, key: Id) -> Packet {
    Packet {
        entity,
        key,
        version: 0,
        len: 0,
        a: [0.; 3],
        b: [0.; 3],
        value: 0.,
        data: [0; 256],
    }
}
impl Packet {
    pub fn bytes(mut self, data: &[u8]) -> Option<Self> {
        self.data.get_mut(..data.len())?.copy_from_slice(data);
        self.len = data.len() as u32;
        Some(self)
    }
    pub fn at(mut self, a: V) -> Self {
        self.a = a;
        self
    }
    pub fn with(mut self, b: V) -> Self {
        self.b = b;
        self
    }
    pub fn scalar(mut self, v: f32) -> Self {
        self.value = v;
        self
    }
    pub fn layout(mut self, version: u32, len: u32) -> Self {
        self.version = version;
        self.len = len;
        self
    }
    pub fn payload(&self) -> &[u8] {
        &self.data[..self.len as usize]
    }
}
pub struct Game<'a>(&'a mut Api);
impl<'a> Game<'a> {
    /// # Safety
    /// The host context and callback must be live and exclusive throughout 'a.
    pub unsafe fn enter(api: &'a mut Api) -> Self {
        Self(api)
    }
    pub fn call(&mut self, op: u32, mut packet: Packet) -> Option<Packet> {
        // SAFETY: Game cannot outlive this tick. The packet is exclusively borrowed.
        unsafe { (self.0.call)(self.0.context, op, &mut packet) }.then_some(packet)
    }
    pub fn query(&mut self, key: Id) -> Vec<Id> {
        let mut out = Vec::new();
        let mut cursor = 0;
        while let Some(p) = self.call(NEXT, request(cursor, key)) {
            cursor = p.entity;
            out.push(cursor);
        }
        out
    }
}

/// Stable scene path, authored component or Component.field ID.
pub fn key(name: &str) -> Id {
    name.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

pub const fn descriptor() -> u64 {
    (2u64 << 48)
        | ((std::mem::size_of::<Api>() as u64) << 32)
        | std::mem::size_of::<Packet>() as u64
}
