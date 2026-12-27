//! A page has no files, so its sessions last as long as it does. See `device.rs`.
use crate::Token;
use std::{io, path::PathBuf};

#[derive(Default)]
pub(crate) struct Held {
    pub tokens: Vec<Token>,
    pub unreadable: bool,
}

pub(crate) enum Replaced {
    Yes(Vec<Token>),
    Changed,
}

pub(crate) struct Device {
    waiting: Vec<Token>,
}

impl Device {
    pub fn new(_: PathBuf, _: String) -> Self {
        Self {
            waiting: Vec::new(),
        }
    }

    pub fn held(&self) -> Held {
        Held {
            tokens: self.waiting.clone(),
            unreadable: false,
        }
    }

    pub fn replace(
        &mut self,
        new: &Token,
        own: &[Token],
        _: &[Token],
        _: Option<&[Token]>,
    ) -> io::Result<Replaced> {
        self.waiting.retain(|token| token != new);
        let moved: Vec<_> = own
            .iter()
            .filter(|own| !self.waiting.contains(own))
            .cloned()
            .collect();
        self.waiting.extend(moved.iter().cloned());
        Ok(Replaced::Yes(moved))
    }

    pub fn forget(&mut self, token: &Token) -> io::Result<()> {
        self.waiting.retain(|held| held != token);
        Ok(())
    }

    pub fn release(&mut self, token: &Token) -> io::Result<()> {
        self.forget(token)
    }
}
