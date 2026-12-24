//! The game's half of `amper agent`. Everything but [`launched`] compiles only with the `agent`
//! feature in a build with debug assertions, so a shipped game cannot contain it.

/// Whether `amper agent` started this process. The engine then refuses servers other than this
/// PC's own, and a game must keep accounts, purchases and updates off. Always false in a shipped
/// game.
pub fn launched() -> bool {
    #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
    {
        key().is_some()
    }
    #[cfg(not(all(feature = "agent", debug_assertions, not(target_arch = "wasm32"))))]
    {
        false
    }
}

/// Whether this process may connect to `authority`, a host with an optional port. An agent's game
/// reaches loopback addresses only.
pub fn may_connect(authority: &str) -> bool {
    !launched() || loopback(authority)
}

fn loopback(authority: &str) -> bool {
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split_once(']').map_or("", |(host, _)| host),
        None => authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host),
    };
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
pub use live::*;

#[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
mod live {
    use serde::Deserialize;
    use std::{
        path::PathBuf,
        sync::{Mutex, OnceLock},
    };

    /// What an agent can ask of a running game.
    #[derive(Deserialize, Debug, Clone)]
    #[serde(tag = "do", rename_all = "snake_case")]
    pub enum Op {
        /// Runs this many frames, then holds. `shot` saves the last one.
        Step {
            /// How many frames to run.
            frames: u32,
            /// The name of the picture to save, without an extension.
            #[serde(default)]
            shot: Option<String>,
        },
        /// Sets named actions, moves the cursor and types text on the next frame.
        Input {
            /// The actions to set.
            #[serde(default)]
            actions: Vec<ActionInput>,
            /// Where to move the cursor, in window pixels.
            #[serde(default)]
            cursor: Option<[f32; 2]>,
            /// Text to type.
            #[serde(default)]
            text: Option<String>,
        },
        /// The screen as an accessibility tree.
        Ui,
        /// Presses the control with this id from [`Op::Ui`].
        Click {
            /// The control's id.
            node: String,
        },
        /// The game's state, goals and legal moves.
        State,
        /// Plays one of the game's legal moves.
        Act {
            /// The move, as [`Op::State`] lists it.
            action: String,
        },
        /// Takes in rules or scripts that changed on disk.
        Reload,
    }
    /// One named action and its state.
    #[derive(Deserialize, Debug, Clone)]
    pub struct ActionInput {
        /// The action's name in the game's input map.
        pub name: String,
        /// Whether it is held down.
        #[serde(default)]
        pub held: bool,
        /// Its two axis values. Both are zero for a button.
        #[serde(default)]
        pub axis: [f32; 2],
    }

    #[derive(Default)]
    pub(crate) struct Pending {
        pub ops: Vec<(u64, Op)>,
        pub stepping: Option<(u64, Option<String>)>,
    }

    pub(super) fn key() -> Option<&'static str> {
        static KEY: OnceLock<Option<String>> = OnceLock::new();
        KEY.get_or_init(|| {
            std::env::var("AMPER_AGENT_KEY")
                .ok()
                .filter(|key| key.len() >= 32)
        })
        .as_deref()
    }
    pub(crate) fn allowed(given: &str) -> bool {
        key().is_some_and(|key| key == given)
    }

    static SHOT: Mutex<Option<PathBuf>> = Mutex::new(None);
    static RESULT: Mutex<Option<Result<String, String>>> = Mutex::new(None);

    /// Screenshots land in the run's folder only: a name is letters, digits, `-` and `_`.
    pub(crate) fn request_shot(name: &str) {
        let plain = !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
        match std::env::var_os("AMPER_AGENT_DIR") {
            Some(dir) if plain => {
                *RESULT.lock().unwrap() = Some(Err("the frame was not drawn".into()));
                *SHOT.lock().unwrap() = Some(PathBuf::from(dir).join(format!("{name}.png")));
            }
            _ => *RESULT.lock().unwrap() = Some(Err("bad screenshot name".into())),
        }
    }
    /// The file the frame being drawn should be saved to.
    pub fn take_shot() -> Option<PathBuf> {
        SHOT.lock().unwrap().take()
    }
    /// Reports how saving the frame went.
    pub fn shot_done(result: Result<PathBuf, String>) {
        *RESULT.lock().unwrap() = Some(result.map(|path| path.display().to_string()));
    }
    pub(crate) fn take_result() -> Option<Result<String, String>> {
        SHOT.lock().unwrap().take();
        RESULT.lock().unwrap().take()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_loopback_counts_as_this_pc() {
        for local in [
            "localhost",
            "localhost:4433",
            "127.0.0.1:1",
            "[::1]:4433",
            "[::1]",
        ] {
            assert!(super::loopback(local), "{local}");
        }
        for other in [
            "example.com:443",
            "192.0.2.1:1",
            "localhost.example.com",
            "127.0.0.1.example.com:1",
            "[::2]:1",
            "",
        ] {
            assert!(!super::loopback(other), "{other}");
        }
    }
}
