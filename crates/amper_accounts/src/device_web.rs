//! A page has no files, so its sessions last as long as it does. See `device.rs`.
use crate::Token;
use std::{io, path::PathBuf};

#[derive(Default)]
pub(crate) struct Held {
    pub tokens: Vec<Token>,
    pub unreadable: bool,
}

pub(crate) enum Replaced {
    Yes,
    Changed,
}

pub(crate) struct Device {
    waiting: Vec<Token>,
}

impl Device {
    /// Holds no session yet. A page has no use for a folder or an origin.
    pub fn new(_: PathBuf, _: String) -> Self {
        Self {
            waiting: Vec::new(),
        }
    }

    /// The sessions that wait in this page.
    pub fn held(&self) -> Held {
        Held {
            tokens: self.waiting.clone(),
            unreadable: false,
        }
    }

    /// Lets `own` wait, except `new`. No other copy can come between.
    pub fn replace(
        &mut self,
        new: &Token,
        own: &[Token],
        _: &[Token],
        _: Option<&[Token]>,
    ) -> io::Result<Replaced> {
        self.waiting.retain(|token| token != new);
        for own in own {
            if !self.waiting.contains(own) {
                self.waiting.push(own.clone());
            }
        }
        Ok(Replaced::Yes)
    }

    /// A page has room for every session.
    pub fn full(&self) -> bool {
        false
    }

    /// The service said that this session has ended.
    pub fn forget(&mut self, token: &Token) -> io::Result<()> {
        self.waiting.retain(|held| held != token);
        Ok(())
    }

    /// The service said that this session is not a guest's, so it needs no waiting place.
    pub fn release(&mut self, token: &Token) -> io::Result<()> {
        self.forget(token)
    }
}
