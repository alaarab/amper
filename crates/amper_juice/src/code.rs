//! Where the code comes from: a folder, or the game itself.
use crate::Error;
use juice::{Built, Engine, Script};
use std::path::{Path, PathBuf};

/// Code in Juice, from [`code!`](crate::code) or from the path of a folder.
#[derive(Clone)]
pub struct Code {
    folder: Option<PathBuf>,
    built: Option<Built>,
}

impl Code {
    /// What [`code!`](crate::code) calls.
    #[doc(hidden)]
    pub fn new(built: Built, folder: &str) -> Self {
        // A game that somebody else runs has no such folder, or not the right one.
        let live = Script::LIVE && !folder.is_empty() && Path::new(folder).is_dir();
        Self {
            folder: live.then(|| folder.into()),
            built: Some(built),
        }
    }
    /// The folder that changes come from, if there is one.
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }
    /// The same code, but without its folder, as in a game that ships.
    #[must_use]
    pub fn built(self) -> Self {
        Self {
            folder: self.folder.filter(|_| self.built.is_none()),
            ..self
        }
    }
    /// Loads code that isn't the rules of a scene, to call its functions yourself. `engine` has
    /// the functions in Rust that it calls.
    ///
    /// # Errors
    /// Says what is wrong in the code, and where.
    pub fn script(self, engine: Engine) -> Result<Script, Error> {
        Ok(match self {
            Self {
                folder: Some(folder),
                ..
            } => Script::load_with(folder, engine)?,
            Self { built, .. } => {
                let built = built.ok_or_else(|| Error("there is no code".into()))?;
                Script::built(built, engine)?
            }
        })
    }
}

impl<P: Into<PathBuf>> From<P> for Code {
    fn from(folder: P) -> Self {
        Self {
            folder: Some(folder.into()),
            built: None,
        }
    }
}

/// The code that `amper_juice_build::rules` or `amper_juice_build::code` built into the game, by
/// the same path. In a build with debug assertions, on a computer, it comes from the folder
/// instead, so that it can change while the game runs.
#[macro_export]
macro_rules! code {
    ($folder:literal) => {
        $crate::Code::new(
            $crate::juice::built!($folder),
            if cfg!(debug_assertions) {
                concat!(env!("CARGO_MANIFEST_DIR"), "/", $folder)
            } else {
                ""
            },
        )
    };
}
