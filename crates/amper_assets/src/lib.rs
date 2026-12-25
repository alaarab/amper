//! Asset import, packing and streaming for the client.
//!
//! `amper_assets` reads glTF (`.glb`) and packed `.zpak` content into a [`Model`], and keeps
//! loading off the frame thread: [`Assets::request`] returns a stable [`ModelId`] at once,
//! the data arrives later, and [`Assets::poll`] reports each arrival. Import tools live here
//! too, so a build step and the runtime share one parser.
//!
//! # Main types
//!
//! - [`Assets`]: the loader. Requests models by path and polls for progress and failures.
//! - [`ModelId`]: a stable id for a requested model, valid before the data arrives.
//! - [`Model`]: meshes, skins, materials, clips and sockets read from one file.
//! - [`AssetEvent`] and [`Progress`]: what finished, failed or is still loading.
//! - [`import`] and [`import_lod`]: convert a glTF or APAK file into a [`Model`].
//! - [`read_model`]: read a model from disk without the async loader.
//! - [`write_zpak`] and [`read_zpak`]: pack and read the shipping container.
//! - [`ZpakStream`] and [`StreamBudget`]: streamed textures with a bounded decode budget.
//! - [`AnimSidecar`]: per-clip foot contacts, markers and root travel from the art export.
//! - [`Mesh`], [`Material`], [`Skin`] and [`Clip`]: the model's parts.
//!
//! # Features
//!
//! - `dev`: watch sources on native and report changes, for hot reload. Off in shipping builds.
//!
//! # Platform notes
//!
//! Native builds decode on worker threads and may stream mip levels. The browser build has no
//! filesystem: it fetches, and decodes textures on the CPU where a GPU format is unavailable.
//!
//! # Example
//!
//! ```no_run
//! use amper_assets::Assets;
//! use amper_client_core::DataRoot;
//!
//! # fn main() -> Result<(), amper_client_core::Error> {
//! let mut assets = Assets::new(DataRoot::new("assets"));
//! let model = assets.request("props/crate.glb")?;
//! loop {
//!     let mut done = false;
//!     assets.poll(|event| {
//!         if let amper_assets::AssetEvent::Ready { id, .. } = event {
//!             done = done || id == model;
//!         }
//!     });
//!     if done {
//!         break;
//!     }
//! }
//! # Ok(())
//! # }
//! ```
#![allow(clippy::disallowed_methods)]

mod compression;
mod cube;
pub use cube::{CubeLoader, GradeLut};
pub mod bake;
mod events;
pub mod font;
mod import;
mod io;
#[cfg(any(test, all(target_arch = "wasm32", feature = "load-profile")))]
pub mod load_profile;
mod loader;
mod tuning;
pub use tuning::Tuning;
mod lod;
pub mod material_file;
mod model;
pub mod occlusion;
pub use lod::{MeshLod, MeshLods};
mod pack;
pub mod retarget;
mod sidecar;
pub mod terrain;
mod texture;
pub mod tracks;

pub use events::ClipEvent;
pub use import::{import, import_lod};
pub use io::{glb_dependencies, read_model};
pub use loader::{
    AssetEvent, Assets, DECODE_BACKLOG_BYTES, FileId, FileState, ModelId, Progress, StreamPack,
};
#[cfg(target_arch = "wasm32")]
pub use loader::{download, show_reload};
pub use model::*;
pub use pack::{
    PACK_VERSION, PackStep, STREAM_MIP_BYTES, STREAM_PACK_SOURCE_BYTES, StreamBudget, StreamLease,
    StreamTurn, ZpakStream, read_zpak, write_zpak, write_zpak_lod,
};
// Existing callers and file extensions keep working across the header change.
pub use pack::{
    PACK_VERSION as ZPAK_VERSION, ZpakStream as PackStream, read_zpak as read_pack,
    write_zpak as write_pack, write_zpak_lod as write_pack_lod,
};
pub use retarget::RetargetSet;
pub use sidecar::{AnimSidecar, ClipMarkers, Marker};
pub use texture::*;
