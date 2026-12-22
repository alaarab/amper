use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::{MessageEvent, Window};
pub(super) struct Bridge {
    last_ack: web_time::Instant,
    outstanding: usize,
    dropped: u64,
    failed: bool,
    socket: Option<web_sys::WebSocket>,
    window: Window,
    parent: Window,
    origin: String,
    queue: Rc<RefCell<Vec<String>>>,
    handler: Closure<dyn FnMut(MessageEvent)>,
}
impl Bridge {
    pub fn connect() -> Option<Self> {
        if !super::LINK {
            return None;
        }
        let window = web_sys::window()?;
        let location = window.location();
        let mode = web_sys::UrlSearchParams::new_with_str(&location.search().ok()?)
            .ok()?
            .get("amper_debug")?;
        let origin = location.origin().ok()?;
        let parent = window.parent().ok()??;
        let socket = if mode == "1" {
            if parent == window || origin == "null" {
                return None;
            }
            None
        } else {
            let port = mode.parse::<u16>().ok()?;
            if port < 1024
                || !matches!(
                    location.hostname().ok()?.as_str(),
                    "localhost" | "127.0.0.1"
                )
            {
                return None;
            }
            Some(web_sys::WebSocket::new(&format!("ws://127.0.0.1:{port}/amper")).ok()?)
        };
        let web = socket.is_some();
        let queue = Rc::new(RefCell::new(Vec::new()));
        let pending = queue.clone();
        let expected = origin.clone();
        let source = parent.clone();
        let handler = Closure::wrap(Box::new(move |event: MessageEvent| {
            if (web
                || (event.origin() == expected
                    && event.source().is_some_and(|s| {
                        s.as_ref() as &wasm_bindgen::JsValue
                            == source.as_ref() as &wasm_bindgen::JsValue
                    })))
                && let Some(line) = event.data().as_string()
                && line.len() <= 65536
            {
                let mut messages = pending.borrow_mut();
                if messages.len() < 64 || (messages.len() < 72 && line == r#"{"op":"ack"}"#) {
                    messages.push(line);
                }
            }
        }) as Box<dyn FnMut(MessageEvent)>);
        if let Some(ws) = &socket {
            ws.set_onmessage(Some(handler.as_ref().unchecked_ref()));
        } else {
            window
                .add_event_listener_with_callback("message", handler.as_ref().unchecked_ref())
                .ok()?;
        }
        Some(Self {
            socket,
            last_ack: web_time::Instant::now(),
            outstanding: 0,
            dropped: 0,
            failed: false,
            window,
            parent,
            origin,
            queue,
            handler,
        })
    }
    pub fn poll(&mut self) -> Option<Vec<String>> {
        let mut lines = self.queue.take();
        lines.retain(|line| {
            if line == r#"{"op":"ack"}"# {
                self.last_ack = web_time::Instant::now();
                self.outstanding = self.outstanding.saturating_sub(1);
                false
            } else {
                true
            }
        });
        if self.socket.as_ref().is_some_and(|ws| ws.ready_state() > 1)
            || self.failed
            || (self.socket.is_none() && self.last_ack.elapsed().as_secs() >= 5)
            || (self.socket.is_some()
                && self.outstanding > 0
                && self.last_ack.elapsed().as_secs() >= 30)
        {
            return None;
        }
        // Keep room for delayed passes before and during the frame, plus the snapshot.
        // Never apply a command unless its reply fits in the acknowledgement window.
        let available = 5usize.saturating_sub(self.outstanding);
        if lines.len() > available {
            self.queue.replace(lines.split_off(available));
        }
        Some(lines)
    }
    pub fn ready(&self) -> bool {
        self.outstanding < 8 && self.socket.as_ref().is_none_or(|ws| ws.ready_state() == 1)
    }
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
    pub fn send(&mut self, value: &impl serde::Serialize) {
        let mut packet = super::PacketWriter::default();
        if !self.ready() || serde_json::to_writer(&mut packet, value).is_err() {
            self.dropped += 1;
            return;
        }
        let line = String::from_utf8(packet.0).unwrap();
        self.failed = if let Some(ws) = &self.socket {
            ws.send_with_str(&line).is_err()
        } else {
            self.parent
                .post_message(&line.into(), &self.origin)
                .is_err()
        };
        if self.outstanding == 0 && self.socket.is_some() {
            self.last_ack = web_time::Instant::now();
        }
        self.outstanding += 1;
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(ws) = &self.socket {
            ws.set_onmessage(None);
            let _ = ws.close();
            return;
        }
        let _ = self
            .window
            .remove_event_listener_with_callback("message", self.handler.as_ref().unchecked_ref());
    }
}
