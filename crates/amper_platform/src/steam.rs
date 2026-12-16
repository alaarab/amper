//! Steam callbacks, overlay and account services for native clients.
use super::{
    AuthError, Desktop, OverlayPage, Platform, PlatformEvent, PlatformKind, TicketRequestId,
    TicketResult, UserInfo,
    join_requests::{JoinRequests, connect_command},
    steam_input::ActionMapping,
    ticket_requests::TicketRequests,
};
use amper_input::{GamepadActionFrame, GamepadActionSet};
use std::{
    ffi::{CString, c_void},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use steamworks::{
    AppId, Callback, CallbackHandle, CallbackResult, Client, OverlayToStoreFlag, SteamAPIInitError,
    sys,
};

/// Native platform adapter that pumps Steam callbacks and manages user services.
pub struct Steam {
    _ticket_callback: CallbackHandle,
    client: Client,
    input: Option<ActionMapping>,
    ticket_responses: Arc<Mutex<Vec<WebApiTicketResponse>>>,
    ticket_requests: TicketRequests<sys::HAuthTicket>,
    join_requests: JoinRequests,
    user: UserInfo,
    overlay_active: bool,
    stats_dirty: bool,
    last_store_attempt: Option<Instant>,
}

impl Steam {
    /// Initialize the configured app. A returned `None` means Steam is relaunching
    /// the app and the caller should exit before creating the window.
    pub fn launch(app_id: u32) -> Result<Option<Self>, SteamAPIInitError> {
        if steamworks::restart_app_if_necessary(AppId(app_id)) {
            return Ok(None);
        }
        let client = Client::init()?;
        let actual = client.utils().app_id().0;
        if actual != app_id {
            return Err(SteamAPIInitError::FailedGeneric(format!(
                "expected Steam app {app_id}, got {actual}"
            )));
        }
        Ok(Some(Self::new(client)))
    }

    fn new(client: Client) -> Self {
        let user = UserInfo {
            id: client.user().steam_id().raw().to_string(),
            name: client.friends().name(),
        };
        let ticket_responses = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::clone(&ticket_responses);
        let ticket_callback = client.register_callback(move |response: WebApiTicketResponse| {
            responses.lock().unwrap().push(response);
        });
        let input = client.input().init(true).then(ActionMapping::default);
        Self {
            _ticket_callback: ticket_callback,
            client,
            input,
            ticket_responses,
            ticket_requests: TicketRequests::new(),
            join_requests: JoinRequests::from_args(std::env::args_os().skip(1)),
            user,
            overlay_active: false,
            stats_dirty: false,
            last_store_attempt: None,
        }
    }

    /// Steam application number reported by the initialized client.
    pub fn app_id(&self) -> u32 {
        self.client.utils().app_id().0
    }

    fn change_achievement(&mut self, name: &str, unlocked: bool) {
        if !valid_name(name) {
            return;
        }
        let stats = self.client.user_stats();
        let achievement = stats.achievement(name);
        let result = if unlocked {
            achievement.set()
        } else {
            achievement.clear()
        };
        if result.is_ok() {
            self.stats_dirty = true;
        } else {
            log::warn!("Steam rejected achievement {name}");
        }
    }
}

impl Platform for Steam {
    fn kind(&self) -> PlatformKind {
        PlatformKind::Steam
    }

    fn poll_gamepad_actions(
        &mut self,
        set: Option<GamepadActionSet<'_>>,
        frame: &mut GamepadActionFrame,
    ) -> bool {
        self.input
            .as_mut()
            .is_some_and(|mapping| mapping.poll(&self.client.input(), set, frame))
    }

    fn overlay_active(&self) -> bool {
        self.overlay_active
    }

    fn unlock(&mut self, achievement: &str) {
        self.change_achievement(achievement, true);
    }

    fn clear_achievement(&mut self, achievement: &str) {
        self.change_achievement(achievement, false);
    }

    fn achievement(&self, achievement: &str) -> Option<bool> {
        valid_name(achievement)
            .then(|| self.client.user_stats().achievement(achievement).get().ok())
            .flatten()
    }

    fn set_stat(&mut self, stat: &str, value: i32) {
        if !valid_name(stat) {
            return;
        }
        if self.client.user_stats().set_stat_i32(stat, value).is_ok() {
            self.stats_dirty = true;
        } else {
            log::warn!("Steam rejected stat {stat}");
        }
    }

    fn stat(&self, stat: &str) -> Option<i32> {
        valid_name(stat)
            .then(|| self.client.user_stats().get_stat_i32(stat).ok())
            .flatten()
    }

    fn store_stats(&mut self) {
        if !self.stats_dirty {
            return;
        }
        self.last_store_attempt = Some(Instant::now());
        if self.client.user_stats().store_stats().is_ok() {
            self.stats_dirty = false;
        } else {
            log::debug!("Steam stats store could not start");
        }
    }

    fn set_presence(&mut self, key: &str, value: &str) {
        if valid_name(key)
            && !value.contains('\0')
            && !self.client.friends().set_rich_presence(key, Some(value))
        {
            log::warn!("Steam rejected rich presence key {key}");
        }
    }

    fn user(&self) -> Option<&UserInfo> {
        Some(&self.user)
    }

    fn is_steam_deck(&self) -> bool {
        self.client.utils().is_steam_running_on_steam_deck() || Desktop.is_steam_deck()
    }

    fn open_overlay(&mut self, page: OverlayPage) {
        let friends = self.client.friends();
        let dialog = match page {
            OverlayPage::Friends => "Friends",
            OverlayPage::Achievements => "Achievements",
            OverlayPage::Settings => "Settings",
            OverlayPage::Store => {
                friends
                    .activate_game_overlay_to_store(AppId(self.app_id()), OverlayToStoreFlag::None);
                return;
            }
        };
        friends.activate_game_overlay(dialog);
    }

    fn set_join_connect(&mut self, connect: Option<&str>) -> bool {
        let friends = self.client.friends();
        match connect {
            Some(connect) => connect_command(connect)
                .is_some_and(|command| friends.set_rich_presence("connect", Some(&command))),
            None => friends.set_rich_presence("connect", None),
        }
    }

    fn open_invite_overlay(&mut self, connect: &str) {
        if let Some(command) = connect_command(connect)
            && command.len() < sys::k_cchMaxRichPresenceValueLength as usize
        {
            self.client
                .friends()
                .activate_invite_dialog_connect_string(&command);
        }
    }

    fn take_join_request(&mut self) -> Option<String> {
        self.join_requests.take()
    }

    #[allow(unsafe_code)]
    fn request_web_api_ticket(&mut self, identity: &str) -> Result<TicketRequestId, AuthError> {
        if !self.client.user().logged_on() {
            return Err(AuthError::NotLoggedOn);
        }
        let identity = CString::new(identity)
            .map_err(|_| AuthError::Steam(sys::EResult::k_EResultInvalidParam as i32))?;
        // steamworks-rs hides the numeric handle, including the invalid sentinel.
        // SAFETY: self.client keeps the Steam user interface initialized, and
        // identity is a live, null-terminated string for the duration of the call.
        let handle = unsafe {
            sys::SteamAPI_ISteamUser_GetAuthTicketForWebApi(
                sys::SteamAPI_SteamUser_v023(),
                identity.as_ptr(),
            )
        };
        if handle == sys::k_HAuthTicketInvalid {
            return Err(AuthError::Steam(sys::EResult::k_EResultFail as i32));
        }
        Ok(self.ticket_requests.start(handle, Instant::now()))
    }

    fn take_web_api_ticket(&mut self, id: TicketRequestId) -> Option<TicketResult> {
        self.ticket_requests.take(id)
    }

    fn cancel_web_api_ticket(&mut self, id: TicketRequestId) {
        self.ticket_requests
            .cancel(id, |handle| cancel_ticket(&self.client, handle));
    }

    fn poll(&mut self, events: &mut Vec<PlatformEvent>) {
        let user_id = self.client.user().steam_id();
        // process_callbacks pumps the same Steam callbacks as run_callbacks and
        // delivers them here on the frame thread.
        self.client.process_callbacks(|event| match event {
            CallbackResult::GameOverlayActivated(event) => {
                self.overlay_active = event.active;
                events.push(PlatformEvent::Overlay(event.active));
                log::info!("Steam overlay active={}", event.active);
            }
            CallbackResult::PersonaStateChange(event) if event.steam_id == user_id => {
                self.user.name = self.client.friends().name();
            }
            CallbackResult::UserStatsStored(event) => {
                log::info!("Steam stats stored: {:?}", event.result);
            }
            // Game servers own rooms. Steam lobbies are outside this flow.
            CallbackResult::GameRichPresenceJoinRequested(event) => {
                self.join_requests.submit(event.connect);
            }
            _ => {}
        });
        self.join_requests.poll(events);
        self.ticket_requests
            .expire(Instant::now(), |handle| cancel_ticket(&self.client, handle));
        let responses = std::mem::take(&mut *self.ticket_responses.lock().unwrap());
        for response in responses {
            self.ticket_requests
                .complete(response.handle, response.result, |handle| {
                    cancel_ticket(&self.client, handle);
                });
        }
        if self.stats_dirty
            && self
                .last_store_attempt
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
        {
            self.store_stats();
        }
    }
}

impl Drop for Steam {
    fn drop(&mut self) {
        if self.input.is_some() {
            self.client.input().shutdown();
        }
        self.ticket_requests
            .cancel_all(|handle| cancel_ticket(&self.client, handle));
    }
}

#[allow(unsafe_code)]
fn cancel_ticket(_client: &Client, handle: sys::HAuthTicket) {
    // SAFETY: the live client keeps Steam initialized, and the request tracker
    // supplies a valid handle from that client exactly once for cancellation.
    unsafe {
        sys::SteamAPI_ISteamUser_CancelAuthTicket(sys::SteamAPI_SteamUser_v023(), handle);
    }
}

struct WebApiTicketResponse {
    handle: sys::HAuthTicket,
    result: TicketResult,
}

// steamworks-rs converts the callback to SteamError without retaining its EResult.
// SAFETY: this callback ID is paired with the SDK's GetTicketForWebApiResponse_t.
#[allow(unsafe_code)]
unsafe impl Callback for WebApiTicketResponse {
    const ID: i32 = sys::GetTicketForWebApiResponse_t_k_iCallback as i32;

    unsafe fn from_raw(raw: *mut c_void) -> Self {
        const OK: i32 = sys::EResult::k_EResultOK as i32;
        const NOT_LOGGED_ON: i32 = sys::EResult::k_EResultNotLoggedOn as i32;
        let response = raw.cast::<sys::GetTicketForWebApiResponse_t>();
        // SAFETY: Steam supplies this callback for the registered ID. Read
        // the result as a 32-bit integer so newer codes stay valid Rust data.
        let (handle, code) = unsafe {
            (
                (&raw const (*response).m_hAuthTicket).read_unaligned(),
                (&raw const (*response).m_eResult)
                    .cast::<i32>()
                    .read_unaligned(),
            )
        };
        let result = match code {
            OK => {
                // SAFETY: These fields are valid for this callback. Copy them
                // before the dispatcher frees the possibly unaligned buffer.
                let (length, ticket) = unsafe {
                    (
                        (&raw const (*response).m_cubTicket).read_unaligned(),
                        (&raw const (*response).m_rgubTicket).read_unaligned(),
                    )
                };
                usize::try_from(length)
                    .ok()
                    .filter(|&len| len != 0)
                    .and_then(|len| ticket.get(..len))
                    .map(<[u8]>::to_vec)
                    .ok_or(AuthError::Steam(sys::EResult::k_EResultBadResponse as i32))
            }
            NOT_LOGGED_ON => Err(AuthError::NotLoggedOn),
            code => Err(AuthError::Steam(code)),
        };
        Self { handle, result }
    }
}

#[cfg(test)]
#[test]
#[allow(unsafe_code)]
fn steam_callback_preserves_unrecognized_result_codes() {
    let mut callback = std::mem::MaybeUninit::<sys::GetTicketForWebApiResponse_t>::zeroed();
    let raw = callback.as_mut_ptr();
    let code = 200;
    // SAFETY: Write the numeric fields into the SDK layout without creating
    // an invalid Rust enum, then pass the live buffer to the callback decoder.
    let response = unsafe {
        (&raw mut (*raw).m_hAuthTicket).write_unaligned(17);
        (&raw mut (*raw).m_eResult)
            .cast::<i32>()
            .write_unaligned(code);
        WebApiTicketResponse::from_raw(raw.cast())
    };
    assert_eq!(response.handle, 17);
    assert_eq!(response.result, Err(AuthError::Steam(code)));
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('\0')
}

mod saves;
