// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where validated links wait for the screen that handles them.
//!
//! The instance handoff puts links here and emits a [`LinkEvent`]. The
//! login screen takes its link with [`LinkInbox::take`] and hands
//! [`AppUri::expose`] to the tracker crate, which parses the token. The
//! inbox never looks past the host.

use gpui::{Context, EventEmitter};

use crate::desktop::uri::{AppUri, UriError, UriTarget};

/// Links waiting to be handled.
#[derive(Default)]
pub struct LinkInbox {
    pending: Vec<AppUri>,
}

/// What the inbox tells its subscribers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkEvent {
    /// A link for `target` is waiting.
    Arrived(UriTarget),
    /// A link was refused; the UI says so (spike S4, finding 14).
    Rejected(UriError),
}

impl EventEmitter<LinkEvent> for LinkInbox {}

/// At most this many links wait; older ones are dropped.
const MAX_PENDING: usize = 8;

impl LinkInbox {
    /// Queues `uris` and reports `rejected`.
    pub fn receive(&mut self, uris: Vec<AppUri>, rejected: &[UriError], cx: &mut Context<Self>) {
        for uri in uris {
            let target = uri.target();
            // A newer link for the same target replaces the older one.
            self.pending.retain(|p| p.target() != target);
            self.pending.push(uri);
            if self.pending.len() > MAX_PENDING {
                self.pending.remove(0);
            }
            cx.emit(LinkEvent::Arrived(target));
        }
        for err in rejected {
            cx.emit(LinkEvent::Rejected(*err));
        }
        cx.notify();
    }

    /// Whether a link for `target` is waiting.
    #[must_use]
    pub fn has(&self, target: UriTarget) -> bool {
        self.pending.iter().any(|p| p.target() == target)
    }

    /// Takes the waiting link for `target`, if any.
    pub fn take(&mut self, target: UriTarget, cx: &mut Context<Self>) -> Option<AppUri> {
        let at = self.pending.iter().position(|p| p.target() == target)?;
        cx.notify();
        Some(self.pending.remove(at))
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use domain::product;
    use gpui::{AppContext as _, TestAppContext};

    use super::*;

    #[gpui::test]
    fn links_wait_until_taken_and_events_announce_them(cx: &mut TestAppContext) {
        let inbox = cx.new(|_| LinkInbox::default());
        let seen = Rc::new(RefCell::new(Vec::new()));
        let _sub = cx.update({
            let seen = Rc::clone(&seen);
            |cx| {
                cx.subscribe(&inbox, move |_, event: &LinkEvent, _| {
                    seen.borrow_mut().push(*event);
                })
            }
        });
        let link = || AppUri::parse(&format!("{}://auth#x", product::URI_SCHEME)).unwrap();
        inbox.update(cx, |inbox, cx| {
            inbox.receive(vec![link(), link()], &[UriError::WrongScheme], cx);
        });
        cx.run_until_parked();
        assert_eq!(
            *seen.borrow(),
            [
                LinkEvent::Arrived(UriTarget::Auth),
                LinkEvent::Arrived(UriTarget::Auth),
                LinkEvent::Rejected(UriError::WrongScheme),
            ]
        );
        inbox.update(cx, |inbox, cx| {
            assert!(inbox.has(UriTarget::Auth));
            assert!(inbox.take(UriTarget::Auth, cx).is_some());
            assert!(
                inbox.take(UriTarget::Auth, cx).is_none(),
                "the newer link replaced the older"
            );
        });
    }
}
