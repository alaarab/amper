use super::{framing::*, *};
use arrayvec::ArrayVec;
use bytes::Bytes;
use js_sys::{ArrayBuffer, Reflect, Uint8Array};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    future::{Future, pending, poll_fn},
    pin::{Pin, pin},
    rc::Rc,
    task::{Poll, Waker},
};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{CloseEvent, Event, MessageEvent, WebSocket, Window};
use web_transport_wasm::{CongestionControl, Session};

mod status;

pub use status::fetch_status;

const WS_SEND_THRESHOLD: usize = 4 * 1024;
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_GRACE: Duration = Duration::from_millis(350);
/// How long an orderly close may take to flush, as on the native client.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const RELIABLE_RETRY: Duration = Duration::from_millis(4);
const INBOUND_DATAGRAMS: usize = 256;

thread_local! {
    static CHOICES: RefCell<BTreeMap<String, (TransportKind, f64)>> = const { RefCell::new(BTreeMap::new()) };
}

/// A browser match client. IO starts immediately in browser-local tasks.
pub struct WebClient {
    shared: Rc<Shared>,
    close_delivered: bool,
}

pub fn connect(config: &ConnectConfig) -> Box<dyn Transport> {
    Box::new(start(config, None))
}

pub fn connect_webtransport(config: &ConnectConfig) -> WebClient {
    start(config, Some(TransportKind::WebTransport))
}

pub fn connect_websocket(config: &ConnectConfig) -> WebClient {
    start(config, Some(TransportKind::WebSocket))
}

fn start(config: &ConnectConfig, forced: Option<TransportKind>) -> WebClient {
    let window = web_sys::window();
    let preferred = forced.unwrap_or_else(|| {
        let now = window.as_ref().map_or(0.0, milliseconds);
        CHOICES.with_borrow_mut(|choices| {
            choices.retain(|_, (_, expires)| *expires > now);
            choices
                .get(&config.authority)
                .map_or(TransportKind::WebTransport, |&(kind, _)| kind)
        })
    });
    let shared = Rc::new(Shared::new(preferred));
    if let Some(window) = window.filter(|_| valid_authority(&config.authority)) {
        spawn_local(run(
            window,
            config.clone(),
            preferred,
            forced.is_none(),
            shared.clone(),
        ));
    } else {
        let mut report = ConnectReport::default();
        let failure = if web_sys::window().is_some() {
            DialFailure::InvalidAuthority
        } else {
            DialFailure::Unavailable
        };
        report.record(preferred, failure);
        shared.report.set(Some(report));
        shared.finish(Close::CONNECTION_LOST);
    }
    WebClient {
        shared,
        close_delivered: false,
    }
}

fn milliseconds(window: &Window) -> f64 {
    window
        .performance()
        .map_or_else(js_sys::Date::now, |timer| timer.now())
}

/// A clock reading comparable with [milliseconds], for stamping arrival and
/// computing message age outside the IO callbacks.
fn now() -> f64 {
    web_sys::window().map_or_else(js_sys::Date::now, |window| milliseconds(&window))
}

fn remember(window: &Window, authority: &str, kind: TransportKind, fallback: bool) {
    if fallback {
        CHOICES.with_borrow_mut(|choices| {
            choices.insert(
                authority.to_owned(),
                (kind, milliseconds(window) + CHOICE_TTL.as_millis() as f64),
            );
        });
    }
}

struct CloseRequest {
    close: Close,
    reason: String,
}

enum Packet {
    Datagram {
        at: f64,
        bytes: Bytes,
    },
    Frame {
        at: f64,
        channel: Channel,
        bytes: Bytes,
    },
}

impl Packet {
    /// Time between the message's arrival and the poll.
    fn age(&self, now: f64) -> Duration {
        let at = match self {
            Self::Datagram { at, .. } | Self::Frame { at, .. } => *at,
        };
        Duration::from_secs_f64(((now - at) / 1000.0).max(0.0))
    }
}

enum Outgoing {
    Control(Bytes),
    Datagram(usize),
}

struct State {
    stats: TransportStats,
    open: bool,
    inbound: VecDeque<Packet>,
    rx_datagrams: usize,
    rx_datagram_window: VecDeque<f64>,
    rx_frame_bytes: usize,
    rx_keyframe_bytes: usize,
    outgoing_datagrams: VecDeque<ArrayVec<u8, MAX_DATAGRAM>>,
    outgoing_control: VecDeque<Bytes>,
    tx_frame_bytes: usize,
    tx_datagram_bytes: usize,
    websocket: Option<WebSocket>,
    request: Option<CloseRequest>,
    ended: Option<Close>,
    /// The game's standing keepalive, empty until it sets one.
    keepalive: ArrayVec<u8, MAX_DATAGRAM>,
    /// Game datagrams counted at the last keepalive check.
    keepalive_seen: u64,
    /// When the last keepalive check saw the game send, or sent the keepalive.
    quiet_since: f64,
    /// When the game last polled, comparable with [milliseconds].
    polled: f64,
    /// Milliseconds the keepalive covers after the last poll.
    keepalive_limit: f64,
    /// Milliseconds of silence before the keepalive and between repeats.
    keepalive_interval: f64,
    /// Reliable bytes a WebSocket holds unpolled before it closes.
    unpolled_frame_cap: usize,
}

const _: () = assert!(WS_OPEN == WebSocket::OPEN);

impl State {
    /// Whether the game may send: the transport is open and, on a WebSocket, the browser has not
    /// begun closing the socket. A socket seen closing closes the transport to the game at once,
    /// which also stops the keepalive; the close event then ends it with the peer's code.
    fn writable(&mut self) -> bool {
        if self.open
            && let Some(socket) = &self.websocket
            && SocketPhase::of(socket.ready_state(), None) != SocketPhase::Open
        {
            self.open = false;
        }
        self.open
    }
}

#[derive(Default)]
struct Signal(RefCell<Option<Waker>>);

impl Signal {
    fn notify(&self) {
        let waker = self.0.borrow_mut().take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    async fn wait_for<T>(&self, mut check: impl FnMut() -> Option<T>) -> T {
        poll_fn(|cx| {
            if let Some(value) = check() {
                Poll::Ready(value)
            } else {
                *self.0.borrow_mut() = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }
}

struct Shared {
    state: RefCell<State>,
    changed: Signal,
    /// Wakes the control reader when a poll takes frames out of a full queue.
    room: Signal,
    report: Cell<Option<ConnectReport>>,
}

impl Shared {
    fn new(kind: TransportKind) -> Self {
        Self {
            state: RefCell::new(State {
                stats: TransportStats::new(kind, 0),
                open: false,
                inbound: VecDeque::with_capacity(INBOUND_DATAGRAMS),
                rx_datagrams: 0,
                rx_datagram_window: VecDeque::with_capacity(200),
                rx_frame_bytes: 0,
                rx_keyframe_bytes: 0,
                outgoing_datagrams: VecDeque::with_capacity(DATAGRAM_QUEUE),
                outgoing_control: VecDeque::new(),
                tx_frame_bytes: 0,
                tx_datagram_bytes: 0,
                websocket: None,
                request: None,
                ended: None,
                keepalive: ArrayVec::new(),
                keepalive_seen: 0,
                quiet_since: 0.0,
                polled: now(),
                keepalive_limit: KEEPALIVE_LIMIT.as_secs_f64() * 1000.0,
                keepalive_interval: KEEPALIVE.as_secs_f64() * 1000.0,
                unpolled_frame_cap: UNPOLLED_FRAME_CAP,
            }),
            changed: Signal::default(),
            room: Signal::default(),
            report: Cell::new(None),
        }
    }

    fn publish(&self, kind: TransportKind, max_datagram: usize, websocket: Option<WebSocket>) {
        let mut state = self.state.borrow_mut();
        state.stats.kind = kind;
        state.stats.max_datagram = max_datagram as u16;
        state.websocket = websocket;
        state.open = true;
    }

    fn finish(&self, close: Close) {
        let mut state = self.state.borrow_mut();
        state.open = false;
        state.ended.get_or_insert(close);
        state.websocket = None;
        drop(state);
        self.changed.notify();
        self.room.notify();
    }

    fn protocol_close(&self) {
        self.request(2, "invalid transport framing");
    }

    fn request(&self, code: u16, reason: &str) {
        let mut state = self.state.borrow_mut();
        state.open = false;
        if state.request.is_none() {
            let end = reason.floor_char_boundary(reason.len().min(123));
            state.request = Some(CloseRequest {
                close: Close::from_code(code),
                reason: reason[..end].to_owned(),
            });
        }
        drop(state);
        self.changed.notify();
    }

    async fn closing(&self) -> Close {
        self.changed
            .wait_for(|| {
                self.state
                    .borrow()
                    .request
                    .as_ref()
                    .map(|request| request.close)
            })
            .await
    }

    fn datagram(&self, bytes: Bytes, at: f64) {
        self.receive_datagram(bytes, at);
        self.keep_alive(at);
    }

    fn receive_datagram(&self, bytes: Bytes, at: f64) {
        let mut state = self.state.borrow_mut();
        while state
            .rx_datagram_window
            .front()
            .is_some_and(|&time| at - time >= 1000.0)
        {
            state.rx_datagram_window.pop_front();
        }
        if bytes.len() > MAX_DATAGRAM {
            state.stats.datagrams_malformed += 1;
            state.stats.datagrams_dropped_inbound += 1;
        } else if state.rx_datagram_window.len() == 200 {
            state.stats.datagrams_dropped_inbound += 1;
        } else {
            state.rx_datagram_window.push_back(at);
            if state.rx_datagrams == INBOUND_DATAGRAMS {
                state.stats.datagrams_dropped_inbound += 1;
            } else {
                state.rx_datagrams += 1;
                state.stats.received(bytes.len(), true);
                state.inbound.push_back(Packet::Datagram { at, bytes });
            }
        }
    }

    fn frame(&self, channel: Channel, bytes: Bytes, at: f64) {
        self.receive_frame(channel, bytes, at);
        self.keep_alive(at);
    }

    fn receive_frame(&self, channel: Channel, bytes: Bytes, at: f64) {
        let mut state = self.state.borrow_mut();
        let cost = bytes.len() + 3;
        if state.ended.is_some() {
            return;
        }
        let keyframe = channel == Channel::Keyframe;
        // A WebSocket hands over every message as it arrives, so it holds
        // them up to its cap. WebTransport waits in `frame_room` instead and
        // never has more than the queue here.
        let limit = if state.websocket.is_some() {
            state.unpolled_frame_cap
        } else {
            FRAME_QUEUE_BYTES
        };
        let full = state.rx_frame_bytes + cost > limit;
        if keyframe && (full || state.rx_keyframe_bytes + cost > KEYFRAME_RECEIVE_BYTES) {
            // The game is not polling. The server resends until it hears an ack.
            return;
        }
        if full {
            drop(state);
            self.request(
                close_code::RECEIVE_QUEUE_OVERFLOW,
                "unpolled reliable frames passed the cap",
            );
            return;
        }
        state.rx_frame_bytes += cost;
        if keyframe {
            state.rx_keyframe_bytes += cost;
        }
        state.stats.received(bytes.len(), false);
        state
            .inbound
            .push_back(Packet::Frame { at, channel, bytes });
    }

    /// Queues the game's keepalive once it has sent no datagram for about
    /// [KEEPALIVE]. [keep_alive] calls this on its ticks, and so does every
    /// arrival: a hidden tab throttles the page's timer, but not a worker's
    /// ticks or network callbacks.
    fn keep_alive(&self, at: f64) {
        let mut state = self.state.borrow_mut();
        if state.keepalive.is_empty() || !state.open || at - state.polled > state.keepalive_limit {
            return;
        }
        let sent = state.stats.datagrams_sent;
        if std::mem::replace(&mut state.keepalive_seen, sent) != sent {
            state.quiet_since = at;
            return;
        }
        if at - state.quiet_since < state.keepalive_interval
            || state.outgoing_datagrams.len() == DATAGRAM_QUEUE
        {
            return;
        }
        state.quiet_since = at;
        let body = state.keepalive.clone();
        state.tx_datagram_bytes += body.len() + 1;
        state.outgoing_datagrams.push_back(body);
        drop(state);
        self.changed.notify();
    }

    /// Waits until the receive queue has room for a control frame of `len`
    /// bytes. While this waits the WebTransport control stream is not read,
    /// so the server is held back by flow control and no frame is dropped.
    async fn frame_room(&self, len: usize) {
        self.room
            .wait_for(|| {
                let state = self.state.borrow();
                (state.ended.is_some() || state.rx_frame_bytes + len + 3 <= FRAME_QUEUE_BYTES)
                    .then_some(())
            })
            .await;
    }

    fn pop_inbound(&self) -> Option<Packet> {
        let mut state = self.state.borrow_mut();
        let packet = state.inbound.pop_front()?;
        if matches!(packet, Packet::Frame { .. }) {
            self.room.notify();
        }
        match &packet {
            Packet::Datagram { .. } => state.rx_datagrams -= 1,
            Packet::Frame { channel, bytes, .. } => {
                state.rx_frame_bytes -= bytes.len() + 3;
                if *channel == Channel::Keyframe {
                    state.rx_keyframe_bytes -= bytes.len() + 3;
                }
            }
        }
        Some(packet)
    }

    fn pop_outgoing(&self, allow_control: bool, datagram: Option<&mut [u8]>) -> Option<Outgoing> {
        let mut state = self.state.borrow_mut();
        if allow_control && let Some(body) = state.outgoing_control.pop_front() {
            state.tx_frame_bytes -= ws_message_len(Some(Channel::Control), body.len());
            return Some(Outgoing::Control(body));
        }
        if let Some(buffer) = datagram
            && state.request.is_none()
            && let Some(body) = state.outgoing_datagrams.pop_front()
        {
            state.tx_datagram_bytes -= body.len() + 1;
            buffer[..body.len()].copy_from_slice(&body);
            return Some(Outgoing::Datagram(body.len()));
        }
        None
    }

    async fn next_outgoing(
        &self,
        allow_control: bool,
        mut datagram: Option<&mut [u8]>,
    ) -> Result<Outgoing, Close> {
        self.changed
            .wait_for(|| {
                let close = self
                    .state
                    .borrow()
                    .request
                    .as_ref()
                    .map(|request| request.close);
                if close.is_some_and(|close| close.reason == CloseReason::SendQueueOverflow) {
                    return close.map(Err);
                }
                self.pop_outgoing(allow_control, datagram.as_deref_mut())
                    .map(Ok)
                    .or_else(|| close.map(Err))
            })
            .await
    }
}

impl Transport for WebClient {
    fn kind(&self) -> TransportKind {
        self.shared.state.borrow().stats.kind
    }

    fn connect_report(&self) -> Option<ConnectReport> {
        self.shared.report.get()
    }

    fn is_open(&self) -> bool {
        self.shared.state.borrow_mut().writable()
    }

    fn max_datagram(&self) -> usize {
        self.shared.state.borrow().stats.max_datagram.into()
    }

    fn send_datagram(&mut self, payload: &[u8]) -> Result<(), SendError> {
        let mut state = self.shared.state.borrow_mut();
        if !state.writable() {
            return Err(SendError::Closed);
        }
        if payload.len() > usize::from(state.stats.max_datagram) {
            return Err(SendError::TooLarge);
        }
        if state.outgoing_datagrams.len() == DATAGRAM_QUEUE
            || state.websocket.as_ref().is_some_and(|ws| {
                ws.buffered_amount() as usize + state.tx_frame_bytes + state.tx_datagram_bytes
                    > WS_SEND_THRESHOLD
            })
        {
            state.stats.datagrams_dropped_local += 1;
            return Err(SendError::Full);
        }
        state.tx_datagram_bytes += payload.len() + 1;
        let datagram = ArrayVec::try_from(payload).expect("datagram size checked");
        state.outgoing_datagrams.push_back(datagram);
        state.stats.sent(payload.len(), true);
        drop(state);
        self.shared.changed.notify();
        Ok(())
    }

    fn send_frame(&mut self, channel: Channel, payload: &[u8]) -> Result<(), SendError> {
        if channel == Channel::Keyframe {
            return Err(SendError::InvalidChannel);
        }
        let mut state = self.shared.state.borrow_mut();
        if !state.writable() {
            return Err(SendError::Closed);
        }
        if payload.len() > MAX_CONTROL {
            return Err(SendError::TooLarge);
        }
        let cost = ws_message_len(Some(channel), payload.len());
        if reliable_send_full(state.tx_frame_bytes, cost) {
            drop(state);
            self.close(3, "reliable send queue full");
            return Err(SendError::Full);
        }
        state.tx_frame_bytes += cost;
        state
            .outgoing_control
            .push_back(Bytes::copy_from_slice(payload));
        state.stats.sent(payload.len(), false);
        drop(state);
        self.shared.changed.notify();
        Ok(())
    }

    fn poll(&mut self, sink: &mut dyn FnMut(Received<'_>)) {
        self.poll_timed(&mut |message, _| sink(message));
    }

    fn poll_timed(&mut self, sink: &mut dyn FnMut(Received<'_>, Duration)) {
        let now = now();
        self.shared.state.borrow_mut().polled = now;
        while let Some(packet) = self.shared.pop_inbound() {
            let age = packet.age(now);
            sink(
                match &packet {
                    Packet::Datagram { bytes, .. } => Received::Datagram(bytes),
                    Packet::Frame { channel, bytes, .. } => Received::Frame(*channel, bytes),
                },
                age,
            );
        }
        if let Some(close) = self
            .shared
            .state
            .borrow()
            .ended
            .filter(|_| !self.close_delivered)
        {
            self.close_delivered = true;
            sink(Received::Closed(close), Duration::ZERO);
        }
    }

    fn stats(&self) -> TransportStats {
        self.shared.state.borrow().stats
    }

    fn close(&mut self, code: u16, reason: &str) {
        self.shared.request(code, reason);
    }

    fn set_keepalive(&mut self, payload: &[u8]) {
        let mut state = self.shared.state.borrow_mut();
        state.keepalive.clear();
        if state.keepalive.try_extend_from_slice(payload).is_err() {
            state.keepalive.clear();
        }
    }

    fn set_keepalive_limit(&mut self, limit: Duration) {
        self.shared.state.borrow_mut().keepalive_limit = limit.as_secs_f64() * 1000.0;
    }

    fn set_keepalive_interval(&mut self, interval: Duration) {
        self.shared.state.borrow_mut().keepalive_interval =
            keepalive_interval(interval).as_secs_f64() * 1000.0;
    }

    fn set_unpolled_frame_cap(&mut self, bytes: usize) {
        self.shared.state.borrow_mut().unpolled_frame_cap = bytes.max(FRAME_QUEUE_BYTES);
    }
}

impl Drop for WebClient {
    fn drop(&mut self) {
        self.shared.request(0, "transport dropped");
    }
}

enum Either<A, B> {
    Left(A),
    Right(B),
}

async fn race<A, B>(left: impl Future<Output = A>, right: impl Future<Output = B>) -> Either<A, B> {
    let (mut left, mut right) = (pin!(left), pin!(right));
    poll_fn(|cx| {
        if let Poll::Ready(value) = left.as_mut().poll(cx) {
            return Poll::Ready(Either::Left(value));
        }
        right.as_mut().poll(cx).map(Either::Right)
    })
    .await
}

struct Timer {
    window: Window,
    id: i32,
    _callback: Closure<dyn FnMut()>,
    signal: Rc<Signal>,
    fired: Rc<Cell<bool>>,
}

impl Timer {
    fn new(window: &Window, duration: Duration) -> Result<Self, JsValue> {
        Self::start(window, duration, false)
    }

    /// Fires every `period`. A hidden tab throttles it, typically to once a second,
    /// and Chrome to once a minute after five minutes hidden.
    fn repeating(window: &Window, period: Duration) -> Result<Self, JsValue> {
        Self::start(window, period, true)
    }

    fn start(window: &Window, duration: Duration, repeat: bool) -> Result<Self, JsValue> {
        let signal = Rc::new(Signal::default());
        let fired = Rc::new(Cell::new(false));
        let callback = Closure::<dyn FnMut()>::new({
            let (signal, fired) = (signal.clone(), fired.clone());
            move || {
                fired.set(true);
                signal.notify();
            }
        });
        let (handler, millis) = (
            callback.as_ref().unchecked_ref(),
            duration.as_millis() as i32,
        );
        let id = if repeat {
            window.set_interval_with_callback_and_timeout_and_arguments_0(handler, millis)?
        } else {
            window.set_timeout_with_callback_and_timeout_and_arguments_0(handler, millis)?
        };
        Ok(Self {
            window: window.clone(),
            id,
            _callback: callback,
            signal,
            fired,
        })
    }

    async fn wait(&self) {
        self.signal
            .wait_for(|| self.fired.get().then_some(()))
            .await;
    }

    /// The next firing of a repeating timer.
    async fn tick(&self) {
        self.signal
            .wait_for(|| self.fired.replace(false).then_some(()))
            .await;
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // Timeouts and intervals share one list, so this clears either.
        self.window.clear_timeout_with_handle(self.id);
    }
}

/// A dedicated worker whose own interval posts the page a message every
/// [KEEPALIVE], firing a repeating [Timer] as that timer's callback does. A
/// browser throttles the timers of a hidden page (Chrome to one wake a second,
/// and to one a minute once a page with a WebSocket has been hidden for five
/// minutes), but not a worker's, and a message is not a timer.
struct WorkerTicks {
    worker: web_sys::Worker,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
}

impl WorkerTicks {
    /// Fails where the page may not start a worker from a blob (no `Worker`,
    /// a `worker-src` policy). A worker that fails to load later posts
    /// nothing. Either way `timer` goes on firing by itself.
    fn start(timer: &Timer) -> Result<Self, JsValue> {
        let source = format!(
            "setInterval(() => postMessage(0), {})",
            KEEPALIVE.as_millis()
        );
        let options = web_sys::BlobPropertyBag::new();
        options.set_type("text/javascript");
        let blob = web_sys::Blob::new_with_str_sequence_and_options(
            &js_sys::Array::of1(&JsValue::from_str(&source)),
            &options,
        )?;
        let url = web_sys::Url::create_object_url_with_blob(&blob)?;
        // The worker has the script's blob from here on; the URL is not needed again.
        let worker = web_sys::Worker::new(&url);
        let _ = web_sys::Url::revoke_object_url(&url);
        let worker = worker?;
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new({
            let (signal, fired) = (timer.signal.clone(), timer.fired.clone());
            move |_| {
                fired.set(true);
                signal.notify();
            }
        });
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        Ok(Self {
            worker,
            _on_message: on_message,
        })
    }
}

impl Drop for WorkerTicks {
    fn drop(&mut self) {
        self.worker.set_onmessage(None);
        self.worker.terminate();
    }
}

/// Checks the game's keepalive four times a second, for when nothing arrives
/// either. The ticks come from a worker, which a hidden tab does not throttle,
/// and from the page's own timer, which it does: the timer alone where no
/// worker can start. [Shared::keep_alive] sends by the time since the last
/// datagram, so two sources of ticks send no more than one. The ticks stop
/// once the transport is no longer open (a close the game asked for, or a
/// socket the browser is closing): the timer and the worker end with them.
async fn keep_alive(window: &Window, shared: &Shared) -> Close {
    if let Ok(timer) = Timer::repeating(window, KEEPALIVE) {
        let _worker = WorkerTicks::start(&timer).ok();
        while shared.state.borrow().open {
            timer.tick().await;
            shared.keep_alive(milliseconds(window));
        }
    }
    pending().await
}

async fn dial<T>(
    window: &Window,
    budget: Duration,
    shared: &Shared,
    attempt: impl Future<Output = Result<T, JsValue>>,
) -> Result<Result<T, DialFailure>, Close> {
    let timer = Timer::new(window, budget).map_err(|_| Close::CONNECTION_LOST)?;
    match race(shared.closing(), race(attempt, timer.wait())).await {
        Either::Left(close) => Err(close),
        Either::Right(Either::Left(result)) => {
            Ok(result.map_err(|_| DialFailure::BrowserHandshake))
        }
        Either::Right(Either::Right(())) => Ok(Err(DialFailure::TimedOut)),
    }
}

async fn run(
    window: Window,
    config: ConnectConfig,
    preferred: TransportKind,
    fallback: bool,
    shared: Rc<Shared>,
) {
    let mut report = ConnectReport {
        cached_websocket: fallback && preferred == TransportKind::WebSocket,
        ..ConnectReport::default()
    };
    let alternate = if preferred == TransportKind::WebTransport {
        TransportKind::WebSocket
    } else {
        TransportKind::WebTransport
    };
    for kind in [preferred, alternate]
        .into_iter()
        .take(if fallback { 2 } else { 1 })
    {
        let failure = if kind == TransportKind::WebTransport {
            let supported = Reflect::get(&js_sys::global(), &"WebTransport".into())
                .is_ok_and(|constructor| constructor.is_function());
            if !supported {
                report.record(kind, DialFailure::Unavailable);
                continue;
            }
            match dial(&window, CONNECT_TIMEOUT, &shared, open_wt(&config)).await {
                Ok(Ok((session, streams))) => {
                    report.selected = Some(kind);
                    shared.report.set(Some(report));
                    shared.publish(kind, datagram_limit(&session), None);
                    remember(&window, &config.authority, kind, fallback);
                    run_wt(&window, session, streams, &shared).await;
                    return;
                }
                Ok(Err(failure)) => failure,
                Err(close) => {
                    shared.finish(close);
                    return;
                }
            }
        } else {
            match dial(
                &window,
                WS_CONNECT_TIMEOUT,
                &shared,
                Socket::connect(&config),
            )
            .await
            {
                Ok(Ok(socket)) => {
                    report.selected = Some(kind);
                    shared.report.set(Some(report));
                    remember(&window, &config.authority, kind, fallback);
                    run_ws(&window, &socket.0, &shared).await;
                    return;
                }
                Ok(Err(failure)) => failure,
                Err(close) => {
                    shared.finish(close);
                    return;
                }
            }
        };
        report.record(kind, failure);
    }
    shared.report.set(Some(report));
    shared.finish(Close::CONNECTION_LOST);
}

struct PendingWt(Option<web_sys::WebTransport>);

impl Drop for PendingWt {
    fn drop(&mut self) {
        if let Some(transport) = &self.0 {
            transport.close();
        }
    }
}

async fn open_wt(
    config: &ConnectConfig,
) -> Result<
    (
        Session,
        (
            web_transport_wasm::SendStream,
            web_transport_wasm::RecvStream,
        ),
    ),
    JsValue,
> {
    // Use the browser constructor here so a timed-out ready promise can be
    // cancelled. The session, datagrams and streams use web-transport-wasm.
    let url = format!("https://{}{MATCH_PATH}", config.authority);
    let raw = start_wt(config, &url)?;
    let mut guard = PendingWt(Some(raw.clone()));
    let _closed = JsFuture::from(raw.closed());
    JsFuture::from(raw.ready()).await?;
    deepen_outgoing_datagrams(&raw);
    let session = Session::new(
        raw,
        url.parse()
            .map_err(|_| JsValue::from_str("invalid WebTransport URL"))?,
    );
    let streams = session
        .open_bi()
        .await
        .map_err(|_| JsValue::from_str("opening control stream failed"))?;
    guard.0.take();
    Ok((session, streams))
}

fn start_wt(config: &ConnectConfig, url: &str) -> Result<web_sys::WebTransport, JsValue> {
    let options = web_sys::WebTransportOptions::new();
    options.set_require_unreliable(true);
    options.set_congestion_control(CongestionControl::LowLatency);
    if let Some(hash) = config.cert_hash {
        let entry = web_sys::WebTransportHash::new();
        entry.set_algorithm("sha-256");
        entry.set_value_u8_array(&Uint8Array::new_from_slice(&hash));
        options.set_server_certificate_hashes(&[entry]);
    }
    web_sys::WebTransport::new_with_options(url, &options)
}

/// Chrome settles a datagram write only when its outgoing queue has room, and the
/// default depth of 1 held each write until the previous datagram
/// had left, about one main-thread turn. A client busy for most of each frame then
/// sent about one datagram per frame, so at 15-30 fps its inputs reached the server
/// late (all substituted) and its acks too late to stop keyframe resends. A queue as
/// deep as ours settles writes at once.
///
/// The attribute was `outgoingHighWaterMark` until the standard renamed it. Firefox 160 knows
/// only the new name and older browsers only the old one.
fn deepen_outgoing_datagrams(transport: &web_sys::WebTransport) {
    let datagrams = transport.datagrams();
    let renamed = JsValue::from("outgoingMaxBufferedDatagrams");
    let name = if Reflect::has(&datagrams, &renamed).unwrap_or(false) {
        renamed
    } else {
        "outgoingHighWaterMark".into()
    };
    let _ = Reflect::set(&datagrams, &name, &JsValue::from(DATAGRAM_QUEUE as u32));
}

async fn run_wt(
    window: &Window,
    session: Session,
    (mut send, mut recv): (
        web_transport_wasm::SendStream,
        web_transport_wasm::RecvStream,
    ),
    shared: &Rc<Shared>,
) {
    let receive_control = async {
        loop {
            match read_frame(&mut recv, Channel::Control).await {
                Ok(Some(frame)) => {
                    // Stamp as soon as the receive completes, before any work
                    // that could wait.
                    let at = milliseconds(window);
                    shared.frame_room(frame.len()).await;
                    shared.frame(Channel::Control, frame, at)
                }
                Ok(None) => return pending().await,
                Err(error) => return error.close(),
            }
        }
    };
    let send_control = async {
        loop {
            let bytes = match shared.next_outgoing(true, None).await {
                Ok(Outgoing::Control(frame)) => frame,
                Ok(Outgoing::Datagram(_)) => unreachable!("control lane"),
                Err(close) => {
                    // As the native client does: finish the stream after the
                    // queued frames and give the server a moment to take them,
                    // so closing the session cannot reset a final Leave.
                    if close.reason != CloseReason::SendQueueOverflow {
                        let _ = send.finish();
                        if let Ok(timer) = Timer::new(window, CLOSE_GRACE) {
                            race(send.closed(), timer.wait()).await;
                        }
                    }
                    return close;
                }
            };
            if let Err(error) = write_frame(&mut send, &bytes).await {
                return error.close();
            }
        }
    };
    let receive_datagrams = async {
        loop {
            match session.recv_datagram().await {
                Ok(body) => {
                    let at = milliseconds(window);
                    shared.state.borrow_mut().stats.max_datagram = datagram_limit(&session) as u16;
                    shared.datagram(body, at);
                }
                Err(error) => return session_close(error),
            }
        }
    };
    let send_datagrams = async {
        let mut bytes = [0; MAX_DATAGRAM];
        loop {
            let len = match shared.next_outgoing(false, Some(&mut bytes)).await {
                Ok(Outgoing::Datagram(len)) => len,
                Ok(Outgoing::Control(_)) => unreachable!("datagram lane"),
                Err(_) => return pending().await,
            };
            let limit = datagram_limit(&session);
            shared.state.borrow_mut().stats.max_datagram = limit as u16;
            if len > limit {
                shared.state.borrow_mut().stats.datagrams_dropped_local += 1;
            } else if let Err(error) =
                poll_fn(|cx| session.poll_send_datagram(cx, &bytes[..len])).await
            {
                return session_close(error);
            }
        }
    };
    let receive_keyframes = async {
        // Keyframe streams being read, and a wake for the loop when one finishes.
        let reading = Rc::new((Cell::new(0), Signal::default()));
        loop {
            // As on the native client, a full set of readers holds back the next
            // accept rather than closing the session. The server opens a stream
            // per keyframe and resends one every 250 ms to a client that stops
            // acknowledging, so a stalled path or a starved hidden page can hand
            // the page a burst of streams whose reads have not finished yet.
            reading
                .1
                .wait_for(|| (reading.0.get() < KEYFRAME_STREAMS).then_some(()))
                .await;
            let mut stream = match session.accept_uni().await {
                Ok(stream) => stream,
                Err(error) => return session_close(error),
            };
            reading.0.set(reading.0.get() + 1);
            let (shared, reading, window) = (shared.clone(), reading.clone(), window.clone());
            spawn_local(async move {
                match read_keyframe(&mut stream).await {
                    Ok(frame) => {
                        // Stamp at receive completion, before queueing.
                        shared.frame(Channel::Keyframe, frame, milliseconds(&window));
                    }
                    Err(WireError::Protocol) => shared.protocol_close(),
                    Err(WireError::Disconnected(_)) => {}
                }
                reading.0.set(reading.0.get() - 1);
                reading.1.notify();
            });
        }
    };
    let closed = async { session_close(session.closed().await) };
    let extra_control = async {
        match session.accept_bi().await {
            Ok(_) => Close::from_code(2),
            Err(error) => session_close(error),
        }
    };
    let close_deadline = async {
        let close = shared.closing().await;
        if let Ok(timer) = Timer::new(window, WRITE_TIMEOUT) {
            timer.wait().await;
        }
        close
    };
    let close = first([
        pin!(receive_control),
        pin!(closed),
        pin!(send_control),
        pin!(receive_datagrams),
        pin!(send_datagrams),
        pin!(receive_keyframes),
        pin!(extra_control),
        pin!(close_deadline),
        pin!(keep_alive(window, shared)),
    ])
    .await;
    {
        let state = shared.state.borrow();
        let reason = state
            .request
            .as_ref()
            .filter(|request| request.close == close)
            .map_or("match connection closed", |request| &request.reason);
        session.close(u32::from(close.code), reason);
    }
    shared.finish(close);
}

async fn first<const N: usize>(mut futures: [Pin<&mut dyn Future<Output = Close>>; N]) -> Close {
    poll_fn(|cx| {
        for future in &mut futures {
            if let Poll::Ready(close) = future.as_mut().poll(cx) {
                return Poll::Ready(close);
            }
        }
        Poll::Pending
    })
    .await
}

struct Socket(WebSocket);

impl Socket {
    async fn connect(config: &ConnectConfig) -> Result<Self, JsValue> {
        let socket = Self(WebSocket::new(&format!(
            "wss://{}{WS_PATH}",
            config.authority
        ))?);
        socket.0.set_binary_type(web_sys::BinaryType::Arraybuffer);
        let signal = Rc::new(Signal::default());
        let changed = Closure::<dyn FnMut(Event)>::new({
            let signal = signal.clone();
            move |_| signal.notify()
        });
        socket.0.set_onopen(Some(changed.as_ref().unchecked_ref()));
        socket.0.set_onclose(Some(changed.as_ref().unchecked_ref()));
        socket.0.set_onerror(Some(changed.as_ref().unchecked_ref()));
        let open = signal
            .wait_for(|| match socket.0.ready_state() {
                WebSocket::CONNECTING => None,
                state => Some(state == WebSocket::OPEN),
            })
            .await;
        socket.0.set_onopen(None);
        socket.0.set_onclose(None);
        socket.0.set_onerror(None);
        if open {
            Ok(socket)
        } else {
            Err("opening WebSocket failed".into())
        }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.0.set_onopen(None);
        self.0.set_onclose(None);
        self.0.set_onerror(None);
        self.0.set_onmessage(None);
        let _ = self.0.close();
    }
}

async fn run_ws(window: &Window, socket: &WebSocket, shared: &Rc<Shared>) {
    let remote_close = Rc::new(Cell::new(None));
    let on_close = Closure::<dyn FnMut(CloseEvent)>::new({
        let (shared, remote_close) = (shared.clone(), remote_close.clone());
        move |event: CloseEvent| {
            remote_close.set(Some(decode_ws_close(event.code())));
            shared.changed.notify();
        }
    });
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new({
        let (shared, window) = (shared.clone(), window.clone());
        move |event: MessageEvent| {
            // Stamp at callback entry: copying and decoding below can pause on
            // a busy main thread and must not count as transit time.
            let at = milliseconds(&window);
            let Ok(buffer) = event.data().dyn_into::<ArrayBuffer>() else {
                shared.protocol_close();
                return;
            };
            if buffer.byte_length() as usize > WS_MAX_MESSAGE {
                shared.protocol_close();
                return;
            }
            let bytes = Bytes::from(Uint8Array::new(&buffer).to_vec());
            match decode_ws(&bytes) {
                Ok((None, body)) => shared.datagram(bytes.slice_ref(body), at),
                Ok((Some(channel), body)) => shared.frame(channel, bytes.slice_ref(body), at),
                Err(_) => shared.protocol_close(),
            }
        }
    });
    socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    shared.publish(TransportKind::WebSocket, MAX_DATAGRAM, Some(socket.clone()));

    let receive = shared.changed.wait_for(|| remote_close.get());
    let send = async {
        // Byte zero is the WebSocket datagram tag.
        let mut datagram = [0; MAX_DATAGRAM + 1];
        loop {
            let (drain, waiting) = {
                let state = shared.state.borrow();
                let next = state
                    .outgoing_control
                    .front()
                    .map_or(0, |body| ws_message_len(Some(Channel::Control), body.len()));
                let buffered = state
                    .websocket
                    .as_ref()
                    .map_or(0, |ws| ws.buffered_amount() as usize);
                // An orderly close still flushes queued control frames, as the
                // native send loop does; an overflow close drops them.
                let flushing = state
                    .request
                    .as_ref()
                    .is_some_and(|request| request.close.reason != CloseReason::SendQueueOverflow);
                (
                    flushing || drain_reliable(state.tx_frame_bytes, buffered, next),
                    !state.outgoing_control.is_empty(),
                )
            };
            let branch = if drain || !waiting {
                SendBranch::Draining
            } else {
                SendBranch::Waiting
            };
            let outgoing = if drain || !waiting {
                shared.next_outgoing(true, Some(&mut datagram[1..])).await
            } else if let Ok(timer) = Timer::new(window, RELIABLE_RETRY) {
                // The browser is still writing reliable bytes. Keep sending
                // datagrams, and retry the reliable queue on a later turn.
                match race(
                    shared.next_outgoing(false, Some(&mut datagram[1..])),
                    timer.wait(),
                )
                .await
                {
                    Either::Left(outgoing) => outgoing,
                    Either::Right(()) => continue,
                }
            } else {
                shared.next_outgoing(false, Some(&mut datagram[1..])).await
            };
            // Read after the wait, right before the send: the browser may have begun closing
            // the socket while it ran, and nothing may reach a socket it is closing.
            match SocketPhase::of(socket.ready_state(), remote_close.get()) {
                SocketPhase::Open => {}
                SocketPhase::Closing => {
                    // The peer's close frame or a network error. The transport closes to the
                    // game, and `receive` ends it with the close event's code.
                    shared.state.borrow_mut().open = false;
                    return pending().await;
                }
                SocketPhase::Closed(close) => return close,
            }
            let sent = match outgoing {
                Ok(Outgoing::Control(body)) => {
                    socket.send_with_u8_array(&encode_ws(Some(Channel::Control), &body))
                }
                Ok(Outgoing::Datagram(len)) => socket.send_with_u8_array(&datagram[..=len]),
                Err(close) => {
                    // Read the queue after the await: the game can enqueue its
                    // Leave while this branch waits on the browser buffer.
                    let control_queued = !shared.state.borrow().outgoing_control.is_empty();
                    if send_step(Some(close.reason), control_queued, branch) == SendStep::Flush {
                        // The loop top sees the orderly close and flushes the
                        // queued control frames before returning it.
                        continue;
                    }
                    return close;
                }
            };
            if sent.is_err() {
                return Close::CONNECTION_LOST;
            }
        }
    };
    let close = match race(receive, race(send, keep_alive(window, shared))).await {
        Either::Left(close) => close,
        Either::Right(Either::Left(close) | Either::Right(close)) => {
            let state = shared.state.borrow();
            let reason = state
                .request
                .as_ref()
                .filter(|request| request.close == close)
                .map_or("match connection closed", |request| &request.reason);
            let _ = socket.close_with_code_and_reason(encode_ws_close(close), reason);
            close
        }
    };
    socket.set_onclose(None);
    socket.set_onmessage(None);
    shared.finish(close);
}
