use super::PlatformEvent;
use std::{collections::VecDeque, ffi::OsStr};

const CONNECT_ARG: &str = "+connect";
const CONNECT_PREFIX: &str = "+connect ";

#[derive(Default)]
pub(super) struct JoinRequests(VecDeque<String>);

impl JoinRequests {
    /// Scan the arguments after argv[0] for the first valid `+connect <string>`.
    /// The OS already removes grouping quotes around a single argument.
    /// Combined arguments and `+connect_lobby` are ignored.
    pub(super) fn from_args(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        let mut requests = Self::default();
        let mut expecting_connect = false;
        for arg in args {
            let arg = arg.as_ref();
            if expecting_connect
                && let Some(connect) = arg.to_str().filter(|value| valid_argument(value))
            {
                requests.0.push_back(connect.to_owned());
                break;
            }
            expecting_connect = arg == CONNECT_ARG;
        }
        requests
    }

    pub(super) fn submit(&mut self, connect: String) {
        let payload = connect
            .strip_prefix(CONNECT_PREFIX)
            .map(|args| {
                let unquoted = args
                    .strip_prefix('"')
                    .and_then(|args| args.strip_suffix('"'));
                unquoted.unwrap_or(args)
            })
            .unwrap_or(&connect);
        if valid_argument(payload) {
            self.0.push_back(payload.to_owned());
        }
    }

    pub(super) fn take(&mut self) -> Option<String> {
        self.0.pop_front()
    }

    pub(super) fn poll(&self, events: &mut Vec<PlatformEvent>) {
        if !self.0.is_empty() {
            events.push(PlatformEvent::JoinRequested);
        }
    }
}

pub(super) fn connect_command(connect: &str) -> Option<String> {
    if !valid_argument(connect)
        || connect.contains(['"', '\'', '\\'])
        || connect.chars().any(char::is_control)
    {
        return None;
    }
    Some(if connect.chars().any(char::is_whitespace) {
        format!("{CONNECT_PREFIX}\"{connect}\"")
    } else {
        format!("{CONNECT_PREFIX}{connect}")
    })
}

fn valid_argument(value: &str) -> bool {
    !value.trim().is_empty() && !value.starts_with(['+', '-'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_arguments_require_a_separate_utf8_connect_value() {
        let cases: &[(&[&str], Option<&str>)] = &[
            (
                &["--fullscreen", "+connect", "room A", "--silent"],
                Some("room A"),
            ),
            (&["+connect", "+connect", "room-B"], Some("room-B")),
            (&["+connect", "first", "+connect", "second"], Some("first")),
            (&["+connect"], None),
            (&["+connect", "--fullscreen"], None),
            (&["+connect", ""], None),
            (
                &[
                    "+connect=room-A",
                    "+connect room-B",
                    "+connect_lobby",
                    "480",
                ],
                None,
            ),
        ];
        for &(args, expected) in cases {
            assert_eq!(
                JoinRequests::from_args(args).take().as_deref(),
                expected,
                "{args:?}"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let args = [OsStr::new("+connect"), OsStr::from_bytes(b"\xff")];
            assert_eq!(JoinRequests::from_args(args).take(), None);
        }
    }

    #[test]
    fn launch_request_is_announced_on_first_poll_and_taken_once() {
        let mut requests = JoinRequests::from_args(["+connect", "cold-room"]);
        let mut events = Vec::new();
        requests.poll(&mut events);
        assert_eq!(events, [PlatformEvent::JoinRequested]);
        assert_eq!(requests.take().as_deref(), Some("cold-room"));
        assert_eq!(requests.take(), None);
        events.clear();
        requests.poll(&mut events);
        assert!(events.is_empty());
    }

    #[test]
    fn running_requests_follow_the_launch_request_in_fifo_order() {
        let mut requests = JoinRequests::from_args(["+connect", "cold-room"]);
        let command = connect_command("invited room").unwrap();
        assert_eq!(command, r#"+connect "invited room""#);
        requests.submit(command);
        requests.submit(String::from("friend-room"));
        let mut events = Vec::new();
        requests.poll(&mut events);
        assert_eq!(events, [PlatformEvent::JoinRequested]);
        assert_eq!(requests.take().as_deref(), Some("cold-room"));
        assert_eq!(requests.take().as_deref(), Some("invited room"));
        assert_eq!(requests.take().as_deref(), Some("friend-room"));
        assert_eq!(requests.take(), None);
    }
}
