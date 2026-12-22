// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The receivers of [`crate::engine::Engine::subscribe`].

use crate::engine::Stats;

/// Each receiver holds at most one snapshot: a new one replaces the one
/// not read yet, so publishing never waits for a reader.
#[derive(Default)]
pub(crate) struct Subscribers {
    senders: Vec<async_channel::Sender<Vec<Stats>>>,
}

impl Subscribers {
    /// A new receiver.
    pub fn add(&mut self) -> async_channel::Receiver<Vec<Stats>> {
        let (tx, rx) = async_channel::bounded(1);
        self.senders.push(tx);
        rx
    }

    /// Whether anyone still listens.
    pub fn is_empty(&mut self) -> bool {
        self.senders.retain(|tx| !tx.is_closed());
        self.senders.is_empty()
    }

    /// Sends `stats` to every receiver still open.
    pub fn publish(&mut self, stats: &[Stats]) {
        self.senders
            .retain(|tx| tx.force_send(stats.to_vec()).is_ok());
    }

    /// Ends every stream.
    pub fn close(&mut self) {
        for tx in self.senders.drain(..) {
            tx.close();
        }
    }
}
