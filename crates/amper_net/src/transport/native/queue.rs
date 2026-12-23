use super::*;
use arrayvec::ArrayString;
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};
use tokio::{sync::Notify, time};

#[cfg(feature = "server")]
mod wake;
#[cfg(feature = "server")]
pub(super) use wake::IoWake;

const RECEIVE_DATAGRAMS: usize = 256;
// Length prefix of a frame record. Inbound records append their arrival stamp;
// outbound records keep the original header so their byte budget is unchanged.
const FRAME_HEADER: usize = 2;
const TIMED_FRAME_HEADER: usize = FRAME_HEADER + 8;
const RELAXED: Ordering = Ordering::Relaxed;
const ACQUIRE: Ordering = Ordering::Acquire;
const RELEASE: Ordering = Ordering::Release;

/// Nanoseconds since `epoch`, used to carry a time through the io thread's ring
/// buffers and atomics. The epoch belongs to the link that reads the stamp back
/// and is taken from the clock the link runs on, so two links never share one:
/// a process-wide epoch read under another runtime's paused clock can be ahead
/// of this link's clock, and every stamp then saturates to zero.
fn stamp_since(epoch: Instant) -> u64 {
    epoch.elapsed().as_nanos() as u64
}

/// Age of a record stamped against `epoch`, at one poll reference instant.
fn stamp_age(epoch: Instant, stamp: u64, polled_at: Instant) -> Duration {
    polled_at
        .saturating_duration_since(epoch)
        .saturating_sub(Duration::from_nanos(stamp))
}

pub(super) struct Datagram {
    len: u16,
    /// Set on the receive path; outbound records carry no arrival time.
    received: Option<Instant>,
    bytes: [u8; MAX_DATAGRAM],
}

impl Datagram {
    fn new(payload: &[u8]) -> Self {
        let mut bytes = [0; MAX_DATAGRAM];
        bytes[..payload.len()].copy_from_slice(payload);
        Self {
            len: payload.len() as u16,
            received: None,
            bytes,
        }
    }

    /// Stamps a datagram the io side has just received.
    fn received(payload: &[u8]) -> Self {
        Self {
            received: Some(Instant::now()),
            ..Self::new(payload)
        }
    }

    fn payload(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    /// Replaces the payload in place; one too long for a datagram empties it.
    fn set(&mut self, payload: &[u8]) {
        let len = if payload.len() <= MAX_DATAGRAM {
            payload.len()
        } else {
            0
        };
        self.bytes[..len].copy_from_slice(&payload[..len]);
        self.len = len as u16;
    }

    fn age(&self, polled_at: Instant) -> Duration {
        self.received
            .map_or(Duration::ZERO, |at| polled_at.saturating_duration_since(at))
    }
}

struct LaneTx<T> {
    queue: Producer<T>,
    signal: Arc<Notify>,
    /// When the lane was made: the base of its arrival stamps.
    epoch: Instant,
}

struct LaneRx<T> {
    queue: Consumer<T>,
    signal: Arc<Notify>,
    epoch: Instant,
}

fn lane<T>(size: usize) -> (LaneTx<T>, LaneRx<T>) {
    let (producer, consumer) = RingBuffer::new(size);
    let signal = Arc::new(Notify::new());
    let epoch = Instant::now();
    (
        LaneTx {
            queue: producer,
            signal: signal.clone(),
            epoch,
        },
        LaneRx {
            queue: consumer,
            signal,
            epoch,
        },
    )
}

impl LaneTx<u8> {
    /// Queues an outbound frame: length then body.
    fn push_frame(&mut self, body: &[u8]) -> Result<(), SendError> {
        let len = (body.len() as u16).to_le_bytes();
        let chunk = self
            .queue
            .write_chunk_uninit(FRAME_HEADER + body.len())
            .map_err(|_| SendError::Full)?;
        chunk.fill_from_iter(len.into_iter().chain(body.iter().copied()));
        Ok(())
    }

    /// Queues an inbound frame with its arrival stamp.
    fn push_frame_timed(&mut self, body: &[u8]) -> Result<(), SendError> {
        let mut header = [0; TIMED_FRAME_HEADER];
        header[..FRAME_HEADER].copy_from_slice(&(body.len() as u16).to_le_bytes());
        header[FRAME_HEADER..].copy_from_slice(&stamp_since(self.epoch).to_le_bytes());
        let chunk = self
            .queue
            .write_chunk_uninit(TIMED_FRAME_HEADER + body.len())
            .map_err(|_| SendError::Full)?;
        chunk.fill_from_iter(header.into_iter().chain(body.iter().copied()));
        Ok(())
    }
}

impl LaneRx<u8> {
    /// Pops an outbound frame record.
    fn pop_frame<'a>(&mut self, buffer: &'a mut [u8]) -> Option<&'a [u8]> {
        let mut header = [0; FRAME_HEADER];
        self.queue.pop_entire_slice(&mut header).ok()?;
        let payload = &mut buffer[..usize::from(u16::from_le_bytes(header))];
        self.queue
            .pop_entire_slice(payload)
            .expect("producer committed the whole frame");
        Some(payload)
    }

    /// Pops an inbound frame record and dates it at one poll reference instant.
    fn pop_frame_timed<'a>(
        &mut self,
        buffer: &'a mut [u8],
        polled_at: Instant,
    ) -> Option<(&'a [u8], Duration)> {
        let mut header = [0; TIMED_FRAME_HEADER];
        self.queue.pop_entire_slice(&mut header).ok()?;
        let len = usize::from(u16::from_le_bytes([header[0], header[1]]));
        let stamp = u64::from_le_bytes(
            header[FRAME_HEADER..]
                .try_into()
                .expect("frame stamp width"),
        );
        let payload = &mut buffer[..len];
        self.queue
            .pop_entire_slice(payload)
            .expect("producer committed the whole frame");
        Some((payload, stamp_age(self.epoch, stamp, polled_at)))
    }
}

struct Sender {
    datagrams: LaneTx<Datagram>,
    control: LaneTx<u8>,
    keyframes: LaneTx<u8>,
}

struct Receiver {
    datagrams: LaneRx<Datagram>,
    control: LaneRx<u8>,
    keyframes: LaneRx<u8>,
}

fn queues(datagrams: usize) -> (Sender, Receiver) {
    let (dtx, drx) = lane(datagrams);
    let (ctx, crx) = lane(FRAME_QUEUE_BYTES);
    let (ktx, krx) = lane(FRAME_QUEUE_BYTES);
    (
        Sender {
            datagrams: dtx,
            control: ctx,
            keyframes: ktx,
        },
        Receiver {
            datagrams: drx,
            control: crx,
            keyframes: krx,
        },
    )
}

#[derive(Default)]
struct Counters {
    bytes: AtomicU64,
    datagrams: AtomicU64,
    dropped: AtomicU64,
}

impl Counters {
    fn count(&self, bytes: usize, datagram: bool) {
        self.bytes.fetch_add(bytes as u64, RELAXED);
        if datagram {
            self.datagrams.fetch_add(1, RELAXED);
        }
    }
}

pub(super) struct CloseRequest {
    pub close: Close,
    pub reason: ArrayString<123>,
}

fn bounded_reason(text: &str) -> ArrayString<123> {
    let mut reason = ArrayString::new();
    let end = text.floor_char_boundary(text.len().min(reason.capacity()));
    let _ = reason.try_push_str(&text[..end]);
    reason
}

pub(super) struct Shared {
    pub(super) player: OnceLock<amper_accounts::ticket::Player>,
    pub(super) login: OnceLock<amper_accounts::ticket::LoginId>,
    pub(super) relay: OnceLock<String>,
    kind: AtomicUsize,
    ready: std::sync::atomic::AtomicBool,
    max_datagram: AtomicUsize,
    rtt_micros: AtomicU64,
    request: OnceLock<CloseRequest>,
    closing: Notify,
    closed: OnceLock<Close>,
    sent: Counters,
    received: Counters,
    malformed: AtomicU64,
    control_dropped: AtomicU64,
    control_delayed: AtomicU64,
    /// Wakes the IO side when the game has polled reliable frames out of a
    /// full receive queue.
    rx_room: Notify,
    /// The IO side holds a control frame it has no room to queue.
    rx_stalled: std::sync::atomic::AtomicBool,
    reports: AtomicU64,
    report_notify: Notify,
    tx_frame_bytes: AtomicUsize,
    tx_keyframes: AtomicUsize,
    tx_pending_bytes: AtomicUsize,
    rx_frame_bytes: AtomicUsize,
    rx_keyframe_bytes: AtomicUsize,
    /// The game's standing keepalive, empty until it sets one.
    keepalive: Mutex<Datagram>,
    /// When the link was made: the base of `polled`.
    epoch: Instant,
    /// The game's last poll, as a [stamp_since] the link's epoch.
    polled: AtomicU64,
    /// Nanoseconds the keepalive covers after the last poll.
    keepalive_limit: AtomicU64,
    /// Nanoseconds of silence before the keepalive and between repeats.
    keepalive_interval: AtomicU64,
}

impl Shared {
    fn new(kind: TransportKind) -> Self {
        Self {
            kind: AtomicUsize::new(kind as usize),
            ready: false.into(),
            max_datagram: 0.into(),
            rtt_micros: 0.into(),
            request: OnceLock::new(),
            player: OnceLock::new(),
            login: OnceLock::new(),
            relay: OnceLock::new(),
            closing: Notify::new(),
            closed: OnceLock::new(),
            sent: Counters::default(),
            received: Counters::default(),
            malformed: 0.into(),
            control_dropped: 0.into(),
            control_delayed: 0.into(),
            rx_room: Notify::new(),
            rx_stalled: false.into(),
            reports: 0.into(),
            report_notify: Notify::new(),
            tx_frame_bytes: 0.into(),
            tx_keyframes: 0.into(),
            tx_pending_bytes: 0.into(),
            rx_frame_bytes: 0.into(),
            rx_keyframe_bytes: 0.into(),
            keepalive: Mutex::new(Datagram::new(&[])),
            epoch: Instant::now(),
            polled: 0.into(),
            keepalive_limit: (KEEPALIVE_LIMIT.as_nanos() as u64).into(),
            keepalive_interval: (KEEPALIVE.as_nanos() as u64).into(),
        }
    }

    pub fn publish(&self, kind: TransportKind, limit: usize) {
        self.kind.store(kind as usize, RELAXED);
        self.max_datagram.store(limit, RELAXED);
        self.ready.store(true, RELEASE);
    }

    pub fn set_max_datagram(&self, limit: usize) {
        self.max_datagram.store(limit, RELAXED);
    }

    pub fn set_rtt(&self, rtt: Option<Duration>) {
        self.rtt_micros.store(
            rtt.map_or(0, |value| value.as_micros().max(1) as u64),
            RELAXED,
        );
    }

    pub fn drop_inbound(&self) {
        self.drop_reported(1);
    }

    pub fn drop_reported(&self, count: u64) {
        self.received.dropped.fetch_add(count, RELAXED);
    }

    pub fn drop_outbound(&self) {
        self.sent.dropped.fetch_add(1, RELAXED);
    }

    pub fn count_control_reply(&self, len: usize) {
        self.sent.count(len, false);
    }

    pub fn count_control_drop(&self) {
        self.control_dropped.fetch_add(1, RELAXED);
    }

    /// Whether the IO side has stopped reading for want of receive room.
    pub fn rx_stalled(&self) -> bool {
        self.rx_stalled.load(RELAXED)
    }

    pub fn count_control_delay(&self) {
        self.control_delayed.fetch_add(1, RELAXED);
    }

    pub fn count_malformed(&self, count: u64) {
        self.malformed.fetch_add(count, RELAXED);
    }

    pub async fn malformed_reports(&self) -> u64 {
        loop {
            let count = self.reports.swap(0, RELAXED);
            if count > 0 {
                return count;
            }
            self.report_notify.notified().await;
        }
    }

    pub fn request_close(&self, close: Close, reason: &str) {
        if self.set_close_request(close, reason) {
            self.closing.notify_waiters();
        }
    }

    fn set_close_request(&self, close: Close, reason: &str) -> bool {
        self.request
            .set(CloseRequest {
                close,
                reason: bounded_reason(reason),
            })
            .is_ok()
    }

    pub fn requested(&self) -> Option<&CloseRequest> {
        self.request.get()
    }

    pub async fn closing(&self) -> &CloseRequest {
        loop {
            let notified = self.closing.notified();
            if let Some(close) = self.request.get() {
                return close;
            }
            notified.await;
        }
    }

    /// The game's keepalive, until it asks to close or has not polled for the
    /// keepalive limit.
    fn keepalive(&self) -> Option<Bytes> {
        let unpolled = stamp_since(self.epoch).saturating_sub(self.polled.load(RELAXED));
        if self.request.get().is_some() || unpolled > self.keepalive_limit.load(RELAXED) {
            return None;
        }
        let keepalive = self
            .keepalive
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (keepalive.len != 0).then(|| Bytes::copy_from_slice(keepalive.payload()))
    }

    fn kind(&self) -> TransportKind {
        match self.kind.load(RELAXED) {
            value if value == TransportKind::WebSocket as usize => TransportKind::WebSocket,
            _ => TransportKind::WebTransport,
        }
    }

    fn datagram_limit(&self) -> usize {
        self.max_datagram.load(RELAXED)
    }

    fn is_open(&self) -> bool {
        self.ready.load(ACQUIRE) && self.request.get().is_none() && self.closed.get().is_none()
    }

    fn stats(&self) -> TransportStats {
        let micros = self.rtt_micros.load(RELAXED);
        TransportStats {
            kind: self.kind(),
            rtt: (micros != 0).then(|| Duration::from_micros(micros)),
            bytes_sent: self.sent.bytes.load(RELAXED),
            bytes_received: self.received.bytes.load(RELAXED),
            datagrams_sent: self.sent.datagrams.load(RELAXED),
            datagrams_received: self.received.datagrams.load(RELAXED),
            datagrams_dropped_local: self.sent.dropped.load(RELAXED),
            max_datagram: self.datagram_limit() as u16,
            datagrams_dropped_inbound: self.received.dropped.load(RELAXED),
            datagrams_malformed: self.malformed.load(RELAXED),
            control_frames_dropped_inbound: self.control_dropped.load(RELAXED),
            control_frames_delayed_inbound: self.control_delayed.load(RELAXED),
        }
    }
}

pub(super) struct GameLink {
    tx: Sender,
    rx: Receiver,
    pub(super) shared: Arc<Shared>,
    websocket_threshold: usize,
    close_delivered: bool,
    #[cfg(feature = "server")]
    wake: Option<wake::LinkWake>,
}

pub(super) struct IoLink {
    #[cfg(feature = "server")]
    pub(super) admission: Option<super::limits::JoinAdmission>,
    pub input: Input,
    pub output: Output,
    pub shared: Arc<Shared>,
}

pub(super) fn pair(kind: TransportKind, server: bool) -> (GameLink, IoLink) {
    let (game_tx, io_rx) = queues(DATAGRAM_QUEUE);
    let (io_tx, game_rx) = queues(RECEIVE_DATAGRAMS);
    let shared = Arc::new(Shared::new(kind));
    (
        GameLink {
            tx: game_tx,
            rx: game_rx,
            shared: shared.clone(),
            websocket_threshold: if server { 8 * 1024 } else { 4 * 1024 },
            close_delivered: false,
            #[cfg(feature = "server")]
            wake: None,
        },
        IoLink {
            #[cfg(feature = "server")]
            admission: None,
            input: Input {
                tx: RefCell::new(io_tx),
                shared: shared.clone(),
            },
            output: Output {
                rx: io_rx,
                shared: shared.clone(),
            },
            shared,
        },
    )
}

#[derive(Clone, Copy)]
enum Signal {
    Datagram,
    Control,
    Keyframe,
    Close,
    #[cfg(feature = "server")]
    Malformed,
}

impl GameLink {
    fn notify_io(&self, signal: Signal) {
        use Signal::*;

        #[cfg(feature = "server")]
        if let Some(wake) = &self.wake {
            wake.notify(signal);
            return;
        }

        match signal {
            Datagram => self.tx.datagrams.signal.notify_one(),
            Control => self.tx.control.signal.notify_one(),
            Keyframe => self.tx.keyframes.signal.notify_one(),
            Close => self.shared.closing.notify_waiters(),
            #[cfg(feature = "server")]
            Malformed => self.shared.report_notify.notify_one(),
        }
    }

    #[cfg(feature = "server")]
    pub fn relay_wakes(&mut self, io: &Arc<IoWake>) -> bool {
        self.wake = wake::LinkWake::reserve(self, io);
        self.wake.is_some()
    }

    #[cfg(feature = "server")]
    pub fn keyframe_pending(&self) -> bool {
        self.shared.tx_keyframes.load(RELAXED) != 0
    }

    #[cfg(feature = "server")]
    pub fn report_malformed(&self) {
        self.shared.reports.fetch_add(1, RELAXED);
        self.notify_io(Signal::Malformed);
    }

    #[cfg(feature = "server")]
    pub fn closed(&self) -> bool {
        self.close_delivered
    }
}

impl GameLink {
    #[inline(never)]
    fn poll_frames(&mut self, polled_at: Instant, sink: &mut dyn FnMut(Received<'_>, Duration)) {
        let mut scratch = [0; MAX_KEYFRAME];
        for (lane, channel) in [
            (&mut self.rx.control, Channel::Control),
            (&mut self.rx.keyframes, Channel::Keyframe),
        ] {
            while let Some((bytes, age)) = lane.pop_frame_timed(&mut scratch, polled_at) {
                let cost = bytes.len() + TIMED_FRAME_HEADER;
                self.shared.rx_frame_bytes.fetch_sub(cost, Ordering::SeqCst);
                if channel == Channel::Keyframe {
                    self.shared.rx_keyframe_bytes.fetch_sub(cost, RELAXED);
                }
                sink(Received::Frame(channel, bytes), age);
            }
        }
        if self.shared.rx_stalled.load(Ordering::SeqCst) {
            self.shared.rx_room.notify_one();
        }
    }
}

impl Transport for GameLink {
    fn kind(&self) -> TransportKind {
        self.shared.kind()
    }

    fn is_open(&self) -> bool {
        self.shared.is_open()
    }

    fn max_datagram(&self) -> usize {
        self.shared.datagram_limit()
    }

    fn send_datagram(&mut self, payload: &[u8]) -> Result<(), SendError> {
        if !self.is_open() {
            return Err(SendError::Closed);
        }
        if payload.len() > self.max_datagram() {
            return Err(SendError::TooLarge);
        }
        let cost = payload.len() + 1;
        if self.kind() == TransportKind::WebSocket
            && self.shared.tx_pending_bytes.load(RELAXED) > self.websocket_threshold
        {
            self.shared.sent.dropped.fetch_add(1, RELAXED);
            return Err(SendError::Full);
        }
        self.shared.tx_pending_bytes.fetch_add(cost, RELAXED);
        if self
            .tx
            .datagrams
            .queue
            .push(Datagram::new(payload))
            .is_err()
        {
            self.shared.tx_pending_bytes.fetch_sub(cost, RELAXED);
            self.shared.sent.dropped.fetch_add(1, RELAXED);
            return Err(SendError::Full);
        }
        self.shared.sent.count(payload.len(), true);
        self.notify_io(Signal::Datagram);
        Ok(())
    }

    fn send_frame(&mut self, channel: Channel, payload: &[u8]) -> Result<(), SendError> {
        if !self.is_open() {
            return Err(SendError::Closed);
        }
        if payload.len() > channel.max_frame() {
            return Err(SendError::TooLarge);
        }
        let cost = payload.len() + FRAME_HEADER;
        if self.shared.tx_frame_bytes.load(RELAXED) + cost > FRAME_QUEUE_BYTES {
            self.close(3, "reliable send queue full");
            return Err(SendError::Full);
        }
        let (queue, signal) = match channel {
            Channel::Control => (&mut self.tx.control, Signal::Control),
            Channel::Keyframe => {
                self.shared.tx_keyframes.fetch_add(1, RELAXED);
                (&mut self.tx.keyframes, Signal::Keyframe)
            }
        };
        let pending_cost = ws_message_len(Some(channel), payload.len());
        self.shared
            .tx_pending_bytes
            .fetch_add(pending_cost, RELAXED);
        self.shared.tx_frame_bytes.fetch_add(cost, RELAXED);
        if let Err(error) = queue.push_frame(payload) {
            if channel == Channel::Keyframe {
                self.shared.tx_keyframes.fetch_sub(1, RELAXED);
            }
            self.shared
                .tx_pending_bytes
                .fetch_sub(pending_cost, RELAXED);
            self.shared.tx_frame_bytes.fetch_sub(cost, RELAXED);
            self.close(3, "reliable send queue full");
            return Err(error);
        }
        self.shared.sent.count(payload.len(), false);
        self.notify_io(signal);
        Ok(())
    }

    fn poll(&mut self, sink: &mut dyn FnMut(Received<'_>)) {
        self.poll_timed(&mut |message, _| sink(message));
    }

    fn poll_timed(&mut self, sink: &mut dyn FnMut(Received<'_>, Duration)) {
        // Load close first. When set, the IO side has committed its final input.
        let closed = self.shared.closed.get().copied();
        // One reference for every message, so a slow callback cannot date a
        // later message earlier than its arrival.
        let polled_at = Instant::now();
        self.shared
            .polled
            .store(stamp_since(self.shared.epoch), RELAXED);
        // A server polls every link each pump and most have no frame. The frame buffer is
        // 16 KiB of stack to zero, so it lives in a call made only when a frame is queued.
        if !(self.rx.control.queue.is_empty() && self.rx.keyframes.queue.is_empty()) {
            self.poll_frames(polled_at, sink);
        }
        while let Ok(datagram) = self.rx.datagrams.queue.pop() {
            sink(
                Received::Datagram(datagram.payload()),
                datagram.age(polled_at),
            );
        }
        if let Some(close) = closed.filter(|_| !self.close_delivered) {
            self.close_delivered = true;
            sink(Received::Closed(close), Duration::ZERO);
        }
    }

    fn stats(&self) -> TransportStats {
        self.shared.stats()
    }

    fn close(&mut self, code: u16, reason: &str) {
        if self
            .shared
            .set_close_request(Close::from_code(code), reason)
        {
            self.notify_io(Signal::Close);
        }
    }

    fn set_keepalive(&mut self, payload: &[u8]) {
        self.shared
            .keepalive
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set(payload);
    }

    fn set_keepalive_limit(&mut self, limit: Duration) {
        let nanos = limit.as_nanos().min(u128::from(u64::MAX)) as u64;
        self.shared.keepalive_limit.store(nanos, RELAXED);
    }

    fn set_keepalive_interval(&mut self, interval: Duration) {
        let nanos = keepalive_interval(interval)
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        self.shared.keepalive_interval.store(nanos, RELAXED);
    }
}

impl Drop for GameLink {
    fn drop(&mut self) {
        self.shared
            .request_close(Close::from_code(0), "transport dropped");
    }
}

impl Drop for IoLink {
    fn drop(&mut self) {
        let _ = self.shared.closed.set(Close::CONNECTION_LOST);
    }
}

impl IoLink {
    pub fn finish(&self, close: Close) {
        let _ = self.shared.closed.set(close);
    }
}

pub(super) struct Input {
    tx: RefCell<Sender>,
    shared: Arc<Shared>,
}

impl Input {
    pub fn datagram(&self, payload: &[u8]) {
        if self
            .tx
            .borrow_mut()
            .datagrams
            .queue
            .push(Datagram::received(payload))
            .is_ok()
        {
            self.shared.received.count(payload.len(), true);
        } else {
            self.shared.drop_inbound();
        }
    }

    pub fn frame(&self, channel: Channel, bytes: &[u8]) -> Result<(), WireError> {
        let cost = bytes.len() + TIMED_FRAME_HEADER;
        let keyframe = channel == Channel::Keyframe;
        let queued = self.shared.rx_frame_bytes.load(RELAXED);
        if keyframe
            && (self.shared.rx_keyframe_bytes.load(RELAXED) + cost > KEYFRAME_RECEIVE_BYTES
                || queued + cost > FRAME_QUEUE_BYTES)
        {
            // The game is not polling. The server resends until it hears an ack.
            return Ok(());
        }
        if queued + cost > FRAME_QUEUE_BYTES {
            return Err(WireError::Disconnected(Close::from_code(3)));
        }
        let mut tx = self.tx.borrow_mut();
        let slot = match channel {
            Channel::Control => &mut tx.control,
            Channel::Keyframe => &mut tx.keyframes,
        };
        self.shared.rx_frame_bytes.fetch_add(cost, RELAXED);
        if slot.push_frame_timed(bytes).is_err() {
            self.shared.rx_frame_bytes.fetch_sub(cost, RELAXED);
            return Err(WireError::Disconnected(Close::from_code(3)));
        }
        if keyframe {
            self.shared.rx_keyframe_bytes.fetch_add(cost, RELAXED);
        }
        self.shared.received.count(bytes.len(), false);
        Ok(())
    }
}

impl Input {
    /// A client's control frame: queued once the receive queue has room. A
    /// game that has stopped polling fills the queue, and from then the caller
    /// reads no more of the stream, so the server is held back by flow control
    /// and no frame is dropped. The game's next poll makes room.
    pub async fn control_when_room(&self, bytes: &[u8]) -> Result<(), WireError> {
        let cost = bytes.len() + TIMED_FRAME_HEADER;
        while self.shared.rx_frame_bytes.load(RELAXED) + cost > FRAME_QUEUE_BYTES {
            // Sequentially consistent with the poll's subtraction and its look
            // at this flag: either this sees the room or the poll sees the flag
            // and leaves a permit.
            self.shared.rx_stalled.store(true, Ordering::SeqCst);
            if self.shared.rx_frame_bytes.load(Ordering::SeqCst) + cost <= FRAME_QUEUE_BYTES {
                break;
            }
            self.shared.rx_room.notified().await;
        }
        self.shared.rx_stalled.store(false, RELAXED);
        self.frame(Channel::Control, bytes)
    }
}

/// Paces a client's keepalive on its IO thread, so it reaches the server even
/// while the game thread is stalled.
pub(super) struct KeepaliveTimer {
    interval: time::Interval,
    seen: u64,
    /// The last game datagram this timer noticed, or its own last keepalive.
    quiet_since: Instant,
}

impl KeepaliveTimer {
    pub fn new(shared: &Shared) -> Self {
        let mut interval = time::interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
        interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        Self {
            interval,
            seen: shared.sent.datagrams.load(RELAXED),
            quiet_since: Instant::now(),
        }
    }

    /// The keepalive, once a whole interval passes with no game datagram:
    /// by default 250-500 ms after the last one, then every 250 ms. The game's
    /// own interval is checked on the same 250 ms tick. Cancel safe.
    pub async fn due(&mut self, shared: &Shared) -> Bytes {
        loop {
            let now = self.interval.tick().await;
            let sent = shared.sent.datagrams.load(RELAXED);
            if std::mem::replace(&mut self.seen, sent) != sent {
                self.quiet_since = now;
                continue;
            }
            let interval = Duration::from_nanos(shared.keepalive_interval.load(RELAXED));
            if now.saturating_duration_since(self.quiet_since) >= interval
                && let Some(body) = shared.keepalive()
            {
                self.quiet_since = now;
                return body;
            }
        }
    }
}

pub(super) struct Output {
    rx: Receiver,
    shared: Arc<Shared>,
}

pub(super) struct Outgoing {
    pub channel: Option<Channel>,
    pub body: Bytes,
    shared: Arc<Shared>,
}

impl Drop for Outgoing {
    fn drop(&mut self) {
        if self.channel == Some(Channel::Keyframe) {
            self.shared.tx_keyframes.fetch_sub(1, RELAXED);
        }
        self.shared
            .tx_pending_bytes
            .fetch_sub(ws_message_len(self.channel, self.body.len()), RELAXED);
        if self.channel.is_some() {
            self.shared
                .tx_frame_bytes
                .fetch_sub(self.body.len() + FRAME_HEADER, RELAXED);
        }
    }
}

pub(super) struct OutgoingLane<'a, T> {
    rx: &'a mut LaneRx<T>,
    shared: &'a Arc<Shared>,
    channel: Option<Channel>,
}

impl Output {
    pub fn lanes(
        &mut self,
    ) -> (
        OutgoingLane<'_, Datagram>,
        OutgoingLane<'_, u8>,
        OutgoingLane<'_, u8>,
    ) {
        (
            OutgoingLane {
                rx: &mut self.rx.datagrams,
                shared: &self.shared,
                channel: None,
            },
            OutgoingLane {
                rx: &mut self.rx.control,
                shared: &self.shared,
                channel: Some(Channel::Control),
            },
            OutgoingLane {
                rx: &mut self.rx.keyframes,
                shared: &self.shared,
                channel: Some(Channel::Keyframe),
            },
        )
    }

    pub async fn next(&mut self) -> Outgoing {
        let (mut datagrams, mut control, mut keyframes) = self.lanes();
        tokio::select! {
            biased;
            item = control.next() => item,
            item = keyframes.next() => item,
            item = datagrams.next() => item,
        }
    }
}

impl<'a> OutgoingLane<'a, Datagram> {
    pub async fn next(&mut self) -> Outgoing {
        loop {
            if let Ok(datagram) = self.rx.queue.pop() {
                return Outgoing {
                    channel: None,
                    body: Bytes::copy_from_slice(datagram.payload()),
                    shared: self.shared.clone(),
                };
            }
            self.rx.signal.notified().await;
        }
    }
}

impl<'a> OutgoingLane<'a, u8> {
    /// The next queued frame. An empty lane is the common answer: `Output::next` asks both frame
    /// lanes each time a datagram wakes a WebSocket connection.
    pub fn pop(&mut self) -> Option<Outgoing> {
        if self.rx.queue.is_empty() {
            return None;
        }
        self.pop_queued()
    }

    /// Kept out of line so `pop` does not zero the 16 KiB frame buffer for an empty lane.
    #[inline(never)]
    fn pop_queued(&mut self) -> Option<Outgoing> {
        let mut scratch = [0; MAX_KEYFRAME];
        let payload = self.rx.pop_frame(&mut scratch)?;
        Some(Outgoing {
            channel: self.channel,
            body: Bytes::copy_from_slice(payload),
            shared: self.shared.clone(),
        })
    }

    pub async fn next(&mut self) -> Outgoing {
        loop {
            if let Some(frame) = self.pop() {
                return frame;
            }
            self.rx.signal.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tokio's paused clock, which moves only when the test advances it.
    async fn advance(by: Duration) {
        time::advance(by).await;
    }

    /// [advance] from a callback that cannot await.
    fn advance_within(by: Duration) {
        let mut advancing = std::pin::pin!(advance(by));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        while std::future::Future::poll(advancing.as_mut(), &mut context).is_pending() {}
    }

    fn paused_now() -> Instant {
        // wall-clock: tokio's paused clock, which only `advance` moves
        Instant::now()
    }

    #[tokio::test(start_paused = true)]
    async fn an_inbound_frame_keeps_its_payload_and_stamp_across_the_ring_end() {
        let (mut tx, mut rx) = lane::<u8>(64);
        // One-byte writes move the producer index through the end of the ring.
        // Starting at offset 60 splits the 10-byte record header across it.
        for _ in 0..60 {
            tx.queue.push(1).unwrap();
            assert_eq!(rx.queue.pop(), Ok(1));
        }

        let mut buffer = [0; 32];
        advance(Duration::from_millis(3)).await;
        tx.push_frame_timed(&[7; 20]).unwrap();
        advance(Duration::from_millis(2)).await;
        let (payload, age) = rx
            .pop_frame_timed(&mut buffer, paused_now())
            .expect("timed record across the ring end");
        assert_eq!(payload, &[7; 20]);
        assert_eq!(age, Duration::from_millis(2));

        tx.push_frame_timed(&[9; 20]).unwrap();
        advance(Duration::from_micros(700)).await;
        let (payload, age) = rx
            .pop_frame_timed(&mut buffer, paused_now())
            .expect("timed record after the wrap");
        assert_eq!(payload, &[9; 20]);
        assert_eq!(age, Duration::from_micros(700));
        assert!(rx.pop_frame_timed(&mut buffer, paused_now()).is_none());
    }

    /// A link dates its messages on its own clock. Another runtime whose paused
    /// clock is an hour ahead makes and uses a link first, as a test on another
    /// thread can; with one epoch for the process that put the epoch ahead of
    /// this link's clock and every age came out short.
    #[test]
    fn a_link_dates_messages_on_its_own_clock_whatever_another_runtime_reads() {
        let paused = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap()
        };
        let aged = |lead: Duration| async move {
            advance(lead).await;
            let (mut link, io) = pair(TransportKind::WebSocket, false);
            advance(Duration::from_millis(1)).await;
            io.input.frame(Channel::Control, b"first").unwrap();
            advance(Duration::from_millis(24)).await;
            let mut ages = Vec::new();
            link.poll_timed(&mut |_, age| ages.push(age));
            ages
        };
        let ours = paused();
        let ahead = paused().block_on(aged(Duration::from_secs(3600)));
        assert_eq!(ahead, [Duration::from_millis(24)]);
        assert_eq!(
            ours.block_on(aged(Duration::ZERO)),
            [Duration::from_millis(24)]
        );
    }

    /// The age of a message is the time from its arrival on the IO side to the
    /// entry of the poll that delivers it, whatever the callbacks before it took.
    #[tokio::test(start_paused = true)]
    async fn a_message_is_dated_from_its_arrival_to_poll_entry() {
        let (mut link, io) = pair(TransportKind::WebSocket, false);
        advance(Duration::from_millis(1)).await;
        io.input.frame(Channel::Control, b"first").unwrap();
        advance(Duration::from_millis(4)).await;
        io.input.datagram(b"second");
        advance(Duration::from_millis(20)).await;

        let mut ages = Vec::new();
        link.poll_timed(&mut |event, age| {
            match event {
                Received::Frame(Channel::Control, b"first") => ages.push(("first", age)),
                Received::Datagram(b"second") => ages.push(("second", age)),
                _ => return,
            }
            // A slow callback must not date the message behind it. Nothing
            // awaits here, so the clock moves under the poll as a slow
            // callback's wall time would.
            advance_within(Duration::from_millis(50));
        });
        ages.sort_unstable();
        assert_eq!(
            ages,
            [
                ("first", Duration::from_millis(24)),
                ("second", Duration::from_millis(20))
            ]
        );
    }

    /// The next keepalive and when it came due since `start`, or `None` if an
    /// hour of the paused clock passes without one.
    async fn due(
        timer: &mut KeepaliveTimer,
        shared: &Shared,
        start: Instant,
    ) -> Option<(Bytes, Duration)> {
        time::timeout(Duration::from_secs(3600), timer.due(shared))
            .await
            .ok()
            .map(|body| (body, paused_now() - start))
    }

    /// When the IO side's keepalive comes due, on the paused clock: 250 to
    /// 500 ms after the game's last datagram, every 250 ms while it stays
    /// silent, never while it sends, and not past the limit since its last poll.
    #[tokio::test(start_paused = true)]
    async fn the_keepalive_is_due_only_while_the_game_is_silent_and_polling() {
        const MS: Duration = Duration::from_millis(1);
        let (mut link, io) = pair(TransportKind::WebTransport, false);
        io.shared.publish(TransportKind::WebTransport, MAX_DATAGRAM);
        let shared = &io.shared;
        let start = paused_now();
        let mut timer = KeepaliveTimer::new(shared);

        // No keepalive is set yet, so none is ever due.
        assert_eq!(due(&mut timer, shared, start).await, None);
        let start = paused_now();
        let mut timer = KeepaliveTimer::new(shared);
        link.set_keepalive(b"here");
        link.poll(&mut |_| {});

        // The tick at 250 ms sees the datagram sent at 100 ms and waits a
        // whole silent interval more.
        advance(100 * MS).await;
        link.send_datagram(b"input").unwrap();
        let here = Bytes::from_static(b"here");
        assert_eq!(
            due(&mut timer, shared, start).await,
            Some((here.clone(), 500 * MS))
        );
        assert_eq!(
            due(&mut timer, shared, start).await,
            Some((here.clone(), 750 * MS))
        );

        // A game that sends every 100 ms leaves no silent interval.
        for _ in 0..20 {
            link.send_datagram(b"input").unwrap();
            assert!(time::timeout(100 * MS, timer.due(shared)).await.is_err());
        }
        assert_eq!(
            due(&mut timer, shared, start).await,
            Some((here.clone(), 3_000 * MS))
        );

        // The limit runs from the game's last poll, here at 3 s.
        link.set_keepalive_limit(600 * MS);
        link.poll(&mut |_| {});
        assert_eq!(
            due(&mut timer, shared, start).await,
            Some((here.clone(), 3_250 * MS))
        );
        assert_eq!(
            due(&mut timer, shared, start).await,
            Some((here.clone(), 3_500 * MS))
        );
        assert_eq!(due(&mut timer, shared, start).await, None);
        // The next poll starts it again, on the next tick.
        link.poll(&mut |_| {});
        let (body, at) = due(&mut timer, shared, start)
            .await
            .expect("the keepalive resumed");
        assert_eq!((body, at.subsec_millis() % 250), (here, 0));

        // At a ten-second interval the next one is ten seconds after the last.
        link.set_keepalive_interval(Duration::from_secs(10));
        link.set_keepalive_limit(Duration::from_secs(60));
        link.poll(&mut |_| {});
        let (_, next) = due(&mut timer, shared, start).await.expect("keepalive");
        assert_eq!(next - at, Duration::from_secs(10));

        // A game that asked to close sends none.
        link.close(0, "done");
        assert_eq!(due(&mut timer, shared, start).await, None);
    }

    #[test]
    fn unpolled_keyframes_are_dropped_and_leave_room_for_control() {
        let (mut link, io) = pair(TransportKind::WebTransport, false);
        io.shared.publish(TransportKind::WebTransport, MAX_DATAGRAM);
        let keyframe = [0x4B; MAX_KEYFRAME];
        // The game is not polling and the server keeps resending.
        for _ in 0..8 {
            assert!(io.input.frame(Channel::Keyframe, &keyframe).is_ok());
        }
        let control = [0x19; MAX_CONTROL];
        let room = (FRAME_QUEUE_BYTES - MAX_KEYFRAME - TIMED_FRAME_HEADER)
            / (MAX_CONTROL + TIMED_FRAME_HEADER);
        for _ in 0..room {
            assert!(io.input.frame(Channel::Control, &control).is_ok());
        }
        // Control frames cannot be dropped, so their overflow still closes.
        assert!(io.input.frame(Channel::Control, &control).is_err());

        let mut received = (0, 0);
        link.poll(&mut |event| match event {
            Received::Frame(Channel::Keyframe, body) => {
                assert_eq!(body, keyframe);
                received.0 += 1;
            }
            Received::Frame(Channel::Control, body) => {
                assert_eq!(body, control);
                received.1 += 1;
            }
            other => panic!("unexpected event: {other:?}"),
        });
        assert_eq!(received, (1, room));
        // Polling frees the keyframe share for the next resend.
        assert!(io.input.frame(Channel::Keyframe, &keyframe).is_ok());
        let mut keyframes = 0;
        link.poll(&mut |event| {
            assert_eq!(event, Received::Frame(Channel::Keyframe, &keyframe));
            keyframes += 1;
        });
        assert_eq!(keyframes, 1);
    }

    #[test]
    fn outbound_frame_records_keep_the_short_header() {
        let (mut tx, mut rx) = lane::<u8>(64);
        tx.push_frame(b"body").unwrap();
        let mut buffer = [0; 16];
        assert_eq!(rx.pop_frame(&mut buffer), Some(&b"body"[..]));
        assert!(rx.pop_frame(&mut buffer).is_none());
    }
}
