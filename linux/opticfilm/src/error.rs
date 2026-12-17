// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
use std::fmt;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no OpticFilm 8300i (USB 07b3:181f) found")]
    NotFound,
    #[error("USB: {0}")]
    Usb(String),
    #[error("scanner: {0}")]
    Device(String),
    #[error("invalid scan request: {0}")]
    InvalidRequest(String),
    #[error("scan stopped")]
    Stopped,
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn device_err(args: fmt::Arguments) -> Error {
    Error::Device(args.to_string())
}

macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::error::device_err(format_args!($($arg)*)))
    };
}
pub(crate) use bail;
