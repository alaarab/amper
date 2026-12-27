//! Marks in the page's local storage. A page holds a Web Lock with the name of its mark, and the
//! browser gives the lock back when the page is gone, however it ended. A browser without Web
//! Locks, or a page without a secure origin, cannot tell a dead mark from that of another tab, so
//! there no start is marked.

use js_sys::{Array, Function, Promise, Reflect};
use std::cell::Cell;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;

/// The browser can be a moment late in giving back the lock of a page that is reloaded.
const RETRIES: u32 = 5;
const RETRY_MS: i32 = 50;
/// The start goes on without a mark after this long.
const GIVE_UP_MS: i32 = 1_000;

thread_local! {
    static PANICKED: Cell<bool> = const { Cell::new(false) };
}

/// A page can go on calling into a program that panicked. Its mark must stay then.
pub(in crate::shell) fn panicked() {
    PANICKED.set(true);
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

pub(super) struct Mark {
    name: String,
    text: String,
    kept: usize,
    /// Gives the lock back.
    release: Function,
}

impl Mark {
    fn put(&self, text: &str) {
        if PANICKED.get() {
            return;
        }
        let done = storage().map(|storage| storage.set_item(&self.name, text));
        if !matches!(done, Some(Ok(()))) {
            log::warn!("could not mark this start");
        }
    }

    /// Takes back what this start tries.
    pub fn cut(&mut self) {
        // Without a text nothing was tried yet.
        if !self.text.is_empty() {
            self.put(&self.text[..self.kept]);
        }
    }

    /// Removes the entry, because this start says nothing about its quality any more.
    pub fn remove(self) {
        if !PANICKED.get()
            && let Some(storage) = storage()
        {
            let _ = storage.remove_item(&self.name);
        }
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        let _ = self.release.call0(&JsValue::UNDEFINED);
    }
}

/// The marks of pages that are gone, and the mark of this one, still empty.
pub(super) async fn open(key: &str) -> (Vec<String>, Option<Mark>) {
    let Some(locks) = locks() else {
        return (Vec::new(), None);
    };
    let prefix = format!("{key}.start.");
    let mut left = names(&prefix);
    let name = format!("{prefix}{:016x}", js_sys::Math::random().to_bits());
    let mark = hold(&locks, &name).await.map(|release| Mark {
        name,
        text: String::new(),
        kept: 0,
        release,
    });
    let mut dead = Vec::new();
    for retry in 0..=RETRIES {
        if left.is_empty() {
            break;
        }
        if retry > 0 {
            let _ = JsFuture::from(timeout(RETRY_MS)).await;
        }
        let Some(held) = held(&locks).await else {
            break;
        };
        let (running, gone) = left.into_iter().partition(|name| held.contains(name));
        left = running;
        dead.extend::<Vec<_>>(gone);
    }
    // Taken only now: a page closed while it waited would lose them.
    let mut found = Vec::new();
    for name in dead {
        if let Some(storage) = storage()
            && let Ok(Some(text)) = storage.get_item(&name)
            && storage.remove_item(&name).is_ok()
        {
            found.push(text);
        }
    }
    (found, mark)
}

fn names(prefix: &str) -> Vec<String> {
    let Some(storage) = storage() else {
        return Vec::new();
    };
    (0..storage.length().unwrap_or(0))
        .filter_map(|index| storage.key(index).ok()?)
        .filter(|name| name.starts_with(prefix))
        .collect()
}

/// `navigator.locks`, which web-sys has only behind `web_sys_unstable_apis`.
fn locks() -> Option<JsValue> {
    let navigator = web_sys::window()?.navigator();
    let locks = Reflect::get(&navigator, &"locks".into()).ok()?;
    locks.is_object().then_some(locks)
}

fn method(object: &JsValue, name: &str) -> Option<Function> {
    Reflect::get(object, &name.into()).ok()?.dyn_into().ok()
}

fn timeout(ms: i32) -> Promise {
    Promise::new(&mut |resolve, _| {
        if let Some(window) = web_sys::window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    })
}

/// What `promise` gives, or `None` if that is nothing or takes too long.
async fn soon(promise: &JsValue) -> Option<JsValue> {
    let either = Array::of2(promise, &timeout(GIVE_UP_MS));
    let value = JsFuture::from(Promise::race(&either)).await.ok()?;
    (!value.is_undefined()).then_some(value)
}

/// The names of the locks that pages of this origin hold. `None` when the browser does not say.
async fn held(locks: &JsValue) -> Option<Vec<String>> {
    let asked = method(locks, "query")?.call0(locks).ok()?;
    let answer = soon(&asked).await?;
    let held = Reflect::get(&answer, &"held".into()).ok()?;
    let held: Array = held.dyn_into().ok()?;
    Some(
        held.iter()
            .filter_map(|lock| Reflect::get(&lock, &"name".into()).ok()?.as_string())
            .collect(),
    )
}

/// A promise and the function that settles it.
fn resolvable() -> Option<(Promise, Function)> {
    let mut resolve = None;
    let promise = Promise::new(&mut |done, _| resolve = Some(done));
    Some((promise, resolve?))
}

/// Takes the lock `name` until the returned function is called or the page is gone.
async fn hold(locks: &JsValue, name: &str) -> Option<Function> {
    let (granted, grant) = resolvable()?;
    let (released, release) = resolvable()?;
    let callback = Closure::once_into_js(move |_: JsValue| -> JsValue {
        let _ = grant.call1(&JsValue::UNDEFINED, &JsValue::TRUE);
        released.into()
    });
    let request: Promise = method(locks, "request")?
        .call2(locks, &name.into(), &callback)
        .ok()?
        .dyn_into()
        .ok()?;
    // A refusal is no error of the page.
    wasm_bindgen_futures::spawn_local(async move {
        let _ = JsFuture::from(request).await;
    });
    if soon(&granted).await.is_none() {
        let _ = release.call0(&JsValue::UNDEFINED);
        return None;
    }
    Some(release)
}

/// The mark exists only once its lock is held, see [`open`].
pub(super) fn write(mark: &mut Option<Mark>, _: &str, text: &str, kept: u64) {
    if let Some(mark) = mark {
        mark.text = text.into();
        mark.kept = kept as usize;
        mark.put(text);
    }
}

pub(super) fn read_drawn(key: &str) -> Option<String> {
    storage()?.get_item(&format!("{key}.drawn")).ok()?
}

pub(super) fn write_drawn(key: &str, text: &str) {
    let done = storage().map(|storage| storage.set_item(&format!("{key}.drawn"), text));
    if !matches!(done, Some(Ok(()))) {
        log::warn!("could not remember the graphics quality that works");
    }
}
