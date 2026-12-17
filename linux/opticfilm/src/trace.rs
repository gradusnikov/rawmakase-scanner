// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! Timed USB register trace for comparing operations with reference logs.
//!
//!   W <reg> <val> | R <reg> <val> | FE <reg> <val> | AHB <addr> <size> | BULK <size> | 8C <reg> <val>
//!
//! A timed trace appends `  @<seconds>` to each line.

use std::io::Write;
use std::time::Instant;

#[derive(Default)]
pub struct Trace {
    out: Option<Box<dyn Write + Send>>,
    /// Wall-clock offset appended to each op (`  @12.345`), for timing analysis.
    started: Option<Instant>,
}

impl Trace {
    pub fn timed(out: Box<dyn Write + Send>) -> Self {
        Self {
            out: Some(out),
            started: Some(Instant::now()),
        }
    }

    pub fn op(&mut self, args: std::fmt::Arguments) {
        if let Some(out) = self.out.as_mut() {
            // Tracing is diagnostic; a failed write must not abort a scan.
            let _ = match self.started {
                Some(t) => writeln!(out, "{args}  @{:.4}", t.elapsed().as_secs_f64()),
                None => writeln!(out, "{args}"),
            };
        }
    }
}
