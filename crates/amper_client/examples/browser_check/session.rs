//! A seat in a match on the loopback server the check script starts (`--serve`), reached the way a
//! game reaches its server: WebTransport pinned to the server's certificate hash, or WSS.

use crate::rules::{self, BOTS, Held, Replicator, SEATS, World};
use amper_client::{
    Error,
    app::{InitCx, SimCx},
    input::ActionId,
    net::{LinkState, MatchLink, RemoteTransport, Sample},
};
use amper_core::Rules;
use amper_net::{
    client::ClientSession,
    transport::{Channel, ConnectConfig, TransportKind, parse_cert_hash},
};
use serde_json::{Value, json};

/// Control frames are a version byte and a kind byte. The server admits a connection on Join; a
/// client sends Leave before it closes.
const VERSION: u8 = 1;
const JOIN: u8 = 1;
const LEAVE: u8 = 2;
/// The server's numbered chatter frames (`--serve --chatter`).
const CHATTER: u8 = 9;
/// A slow walk, so the unit is still far from the arena wall after a minute.
const WALK: i8 = 17;

pub struct Session {
    link: MatchLink<World, Replicator, BOTS, 0>,
    forward: ActionId,
    joined: bool,
    left: bool,
    /// `keepalive=off`: the negative control, a client that goes silent when its frames stop.
    keepalive: bool,
    /// Chatter frames received, and whether each carried the next number.
    chatter: u32,
    chatter_in_order: bool,
}

impl Session {
    /// `?server=HOST:PORT&certHash=HEX&transport=webtransport|websocket[&keepalive=off][&keepaliveLimit=S]
    /// [&keepaliveInterval=MS][&keepaliveWorker=off]`; no `server` means no session.
    pub fn new(cx: &mut InitCx<'_>) -> Result<Option<Self>, Error> {
        let Some(query) = web_sys::window()
            .and_then(|window| window.location().search().ok())
            .and_then(|search| web_sys::UrlSearchParams::new_with_str(&search).ok())
        else {
            return Ok(None);
        };
        let Some(server) = query.get("server") else {
            return Ok(None);
        };
        let mut config = ConnectConfig::new(server);
        if let Some(hash) = query.get("certHash") {
            config.cert_hash = Some(parse_cert_hash(&hash).ok_or("certHash is not a SHA-256")?);
        }
        let selection = match query.get("transport").as_deref() {
            Some("webtransport") => RemoteTransport::WebTransport,
            Some("websocket") => RemoteTransport::WebSocket,
            _ => return Err("transport must be webtransport or websocket".into()),
        };
        let session = ClientSession::new(
            rules::session_config(),
            Some((World::new(&rules::BUILT_IN, 1), 0, SEATS)),
            rules::bounds(),
        );
        // `keepaliveWorker=off`: a page with no `Worker`, so the transport's keepalive has only the
        // page's timer, which a hidden tab throttles.
        if query.get("keepaliveWorker").as_deref() == Some("off")
            && let Some(window) = web_sys::window()
        {
            js_sys::Reflect::set(&window, &"Worker".into(), &wasm_bindgen::JsValue::UNDEFINED)
                .map_err(|_| "the page's Worker cannot be taken away")?;
        }
        let mut link = MatchLink::dial(&config, selection, session);
        // `keepaliveLimit=SECONDS`: for a check that hides the tab longer than the default 120 s.
        if let Some(limit) = query
            .get("keepaliveLimit")
            .and_then(|limit| limit.parse().ok())
        {
            link.transport()
                .set_keepalive_limit(std::time::Duration::from_secs(limit));
        }
        // `keepaliveInterval=MILLISECONDS`: a game's own interval in place of the default 250 ms.
        if let Some(interval) = query
            .get("keepaliveInterval")
            .and_then(|interval| interval.parse().ok())
        {
            link.transport()
                .set_keepalive_interval(std::time::Duration::from_millis(interval));
        }
        Ok(Some(Self {
            link,
            forward: cx.input.action("forward"),
            joined: false,
            left: false,
            keepalive: query.get("keepalive").as_deref() != Some("off"),
            chatter: 0,
            chatter_in_order: true,
        }))
    }

    pub fn simulate(&mut self, cx: &mut SimCx<'_>) {
        if !self.joined && self.link.transport().is_open() {
            self.joined = self
                .link
                .transport()
                .send_frame(Channel::Control, &[VERSION, JOIN])
                .is_ok();
        }
        let forward = self.forward;
        let (chatter, in_order) = (&mut self.chatter, &mut self.chatter_in_order);
        self.link.simulate_with_control(
            cx,
            &mut |input| Sample {
                held: Held {
                    move_z: if input.state.held(forward) { -WALK } else { 0 },
                    ..Held::default()
                },
                press: None,
                request: None,
            },
            |frame| {
                if let [VERSION, CHATTER, a, b, c, d, ..] = *frame {
                    *in_order &= u32::from_le_bytes([a, b, c, d]) == *chatter;
                    *chatter += 1;
                }
            },
        );
        if !self.keepalive {
            // The session stores its keepalive during the frame; take it away again.
            self.link.transport().set_keepalive(&[]);
        }
    }

    /// Says goodbye on the control stream, then closes: the server must see both, in that order.
    pub fn leave(&mut self) {
        let sent = self
            .link
            .transport()
            .send_frame(Channel::Control, &[VERSION, LEAVE]);
        self.link.transport().close(0, "leave");
        self.left = sent.is_ok();
    }

    pub fn state(&self) -> Value {
        let view = self.link.view();
        let state = match self.link.state() {
            LinkState::Connecting => "connecting",
            LinkState::Joining => "joining",
            LinkState::Live => "live",
            LinkState::Reconnecting => "reconnecting",
            LinkState::Ended(Ok(())) => "ended",
            LinkState::Ended(Err(_)) => "closed",
        };
        json!({
            "state": state,
            "transport": view.stats.transport.map(|kind| match kind {
                TransportKind::WebTransport => "webtransport",
                TransportKind::WebSocket => "websocket",
                TransportKind::Memory => "memory",
            }),
            "close_code": self.link.session().closed().map(|close| close.code),
            "left": self.left,
            "chatter": self.chatter,
            "chatter_in_order": self.chatter_in_order,
            "position": view.local.as_ref().map(|unit| {
                let position = unit.curr.position();
                [position.x, position.y]
            }),
        })
    }
}
