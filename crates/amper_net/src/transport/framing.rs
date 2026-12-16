use super::*;
use bytes::{BufMut, Bytes, BytesMut};
use web_transport_trait::{RecvStream, SendStream, Session};

pub(super) const MATCH_PATH: &str = "/match";
pub(super) const WS_PATH: &str = "/match/ws";
pub(super) const WS_MAX_MESSAGE: usize = MAX_KEYFRAME + 4;
const WS_CLOSE_BASE: u16 = 4000;
const WS_CLOSE_LOST: u16 = 4999;
const MAX_PREFIX: usize = 3;

#[derive(Debug)]
pub(super) enum WireError {
    Protocol,
    Disconnected(Close),
}

impl WireError {
    pub fn close(self) -> Close {
        match self {
            Self::Protocol => Close::from_code(2),
            Self::Disconnected(close) => close,
        }
    }
}

pub(super) fn session_close(error: impl web_transport_trait::Error) -> Close {
    error
        .session_error()
        .and_then(|(code, _)| u16::try_from(code).ok())
        .map_or(Close::CONNECTION_LOST, Close::from_code)
}

pub(super) fn datagram_limit(session: &impl Session) -> usize {
    session.max_datagram_size().min(MAX_DATAGRAM)
}

// Unsigned LEB128, limited to the three bytes needed for a 16 KiB frame.
fn prefix(mut len: usize) -> ([u8; MAX_PREFIX], usize) {
    let mut bytes = [0; MAX_PREFIX];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = (len & 0x7f) as u8;
        len >>= 7;
        if len == 0 {
            return (bytes, index + 1);
        }
        *byte |= 0x80;
    }
    unreachable!("reliable frame exceeds its size cap")
}

fn decode_prefix(bytes: &[u8], limit: usize) -> Result<Option<(usize, usize)>, WireError> {
    let mut len = 0;
    for (index, &byte) in bytes.iter().take(MAX_PREFIX).enumerate() {
        let value = usize::from(byte & 0x7f);
        len |= value << (index * 7);
        if len > limit || (index > 0 && byte == 0) {
            return Err(WireError::Protocol);
        }
        if byte & 0x80 == 0 {
            return Ok(Some((len, index + 1)));
        }
    }
    if bytes.len() >= MAX_PREFIX {
        return Err(WireError::Protocol);
    }
    Ok(None)
}

pub(super) async fn write_frame(
    stream: &mut impl SendStream,
    body: &[u8],
) -> Result<(), WireError> {
    let (prefix, len) = prefix(body.len());
    stream
        .write_all(&prefix[..len])
        .await
        .map_err(stream_error)?;
    stream.write_all(body).await.map_err(stream_error)
}

/// Reads exactly one frame, or a clean FIN at a frame boundary.
pub(super) async fn read_frame(
    stream: &mut impl RecvStream,
    channel: Channel,
) -> Result<Option<Bytes>, WireError> {
    let mut header = [0; MAX_PREFIX];
    for index in 0..MAX_PREFIX {
        if stream
            .read(&mut header[index..=index])
            .await
            .map_err(stream_error)?
            .is_none()
        {
            return if index == 0 {
                Ok(None)
            } else {
                Err(WireError::Protocol)
            };
        }
        if let Some((len, _)) = decode_prefix(&header[..=index], channel.max_frame())? {
            let mut body = vec![0; len];
            let mut offset = 0;
            while offset < len {
                let count = stream
                    .read(&mut body[offset..])
                    .await
                    .map_err(stream_error)?
                    .ok_or(WireError::Protocol)?;
                offset += count;
            }
            return Ok(Some(Bytes::from(body)));
        }
    }
    Err(WireError::Protocol)
}

pub(super) async fn read_keyframe(stream: &mut impl RecvStream) -> Result<Bytes, WireError> {
    let body = read_frame(stream, Channel::Keyframe)
        .await?
        .ok_or(WireError::Protocol)?;
    if stream.read(&mut [0]).await.map_err(stream_error)?.is_some() {
        return Err(WireError::Protocol);
    }
    Ok(body)
}

pub(super) fn stream_error(error: impl web_transport_trait::Error) -> WireError {
    WireError::Disconnected(session_close(error))
}

pub(super) fn encode_ws(channel: Option<Channel>, body: &[u8]) -> Bytes {
    let mut bytes = BytesMut::with_capacity(ws_message_len(channel, body.len()));
    bytes.put_u8(match channel {
        None => 0,
        Some(Channel::Control) => 1,
        Some(Channel::Keyframe) => 2,
    });
    if channel.is_some() {
        let (prefix, len) = prefix(body.len());
        bytes.extend_from_slice(&prefix[..len]);
    }
    bytes.extend_from_slice(body);
    bytes.freeze()
}

pub(super) fn decode_ws(bytes: &[u8]) -> Result<(Option<Channel>, &[u8]), WireError> {
    let (&tag, body) = bytes.split_first().ok_or(WireError::Protocol)?;
    let channel = match tag {
        0 => return Ok((None, body)),
        1 => Channel::Control,
        2 => Channel::Keyframe,
        _ => return Err(WireError::Protocol),
    };
    let (len, used) = decode_prefix(body, channel.max_frame())?.ok_or(WireError::Protocol)?;
    let body = &body[used..];
    if body.len() != len {
        return Err(WireError::Protocol);
    }
    Ok((Some(channel), body))
}

pub(super) fn ws_message_len(channel: Option<Channel>, len: usize) -> usize {
    len + 1 + channel.map_or(0, |_| prefix(len).1)
}

pub(super) fn encode_ws_close(close: Close) -> u16 {
    if close.code < WS_CLOSE_LOST - WS_CLOSE_BASE {
        WS_CLOSE_BASE + close.code
    } else {
        WS_CLOSE_LOST
    }
}

pub(super) fn decode_ws_close(code: u16) -> Close {
    match code {
        1000 => Close::from_code(0),
        WS_CLOSE_LOST => Close::CONNECTION_LOST,
        WS_CLOSE_BASE..WS_CLOSE_LOST => Close::from_code(code - WS_CLOSE_BASE),
        _ => Close::CONNECTION_LOST,
    }
}

#[cfg(any(feature = "client-native", feature = "client-web"))]
pub(super) fn valid_authority(authority: &str) -> bool {
    !authority.is_empty()
        && !authority.contains(['@', '/', '?', '#', '\\'])
        && !authority.chars().any(char::is_whitespace)
}
