// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The controls of video in the window (M4, ADR 0035): the keys, and
//! when the Now playing bar and the pointer hide over the video.
//!
//! - **The keys** work while a file plays in the window, wherever focus
//!   is, except in a text field, a menu, the palette, a dialog or the
//!   reader. They are GPUI actions bound in the [`KEY_CONTEXT`] context,
//!   which the root adds to its own only while video plays in the window
//!   and nothing is open over it ([`key_bindings`]). mpv's own window
//!   handled them before; the helper's mpv has no window and no input.
//! - **Auto-hide** ([`AutoHide`]): while the video plays, the bar fades
//!   out after [`HIDE_AFTER`] without pointer motion or a key, and the
//!   pointer hides with it while it is over the video. Motion or a key
//!   shows both again. The bar never hides while paused, while the
//!   pointer is on it, or while one of its menus is open or one of its
//!   sliders held.

use std::time::{Duration, Instant};

use gpui::{KeyBinding, Keystroke, Window, actions};

actions!(
    video,
    [
        /// Play or pause.
        TogglePlay,
        /// Seek back [`SEEK_STEP`] seconds.
        SeekBack,
        /// Seek forward [`SEEK_STEP`] seconds.
        SeekForward,
        /// The volume up [`VOLUME_STEP`].
        VolumeUp,
        /// The volume down [`VOLUME_STEP`].
        VolumeDown,
        /// Mute or unmute.
        ToggleMute,
        /// The window fullscreen with only the video, or back.
        ToggleFullscreen,
        /// Leave fullscreen; anything else Escape does when not in it.
        LeaveFullscreen,
        /// Hide the pointer until it moves ([`hide_pointer`]).
        HidePointer,
        /// Play the next episode now, when there is one.
        NextEpisode,
    ]
);

/// The context the root adds while video plays in the window and
/// nothing is open over it.
pub const KEY_CONTEXT: &str = "video";

/// Where the keys work: in [`KEY_CONTEXT`], never in a text field, a
/// menu or the reader, whose own keys these would take. The palette and
/// the dialogs take the context away from the root while they are open.
const WHERE: &str = "video && !TextField && !TextArea && !Select && !MultiSelect && !YearPicker && !ScoreMenu && !ReaderView";

/// A seek by key, seconds.
pub const SEEK_STEP: f64 = 5.0;
/// A volume step by key or by the scroll wheel.
pub const VOLUME_STEP: u8 = 5;
/// The loudest the controls set. mpv goes to 130 by amplifying, which
/// clips; the bar's slider stops at 100.
pub const MAX_VOLUME: u8 = 100;

/// The key [`hide_pointer`] dispatches: a function key no keyboard in
/// use has, which types nothing.
const HIDE_KEY: &str = "f35";

/// The keys, in [`KEY_CONTEXT`]. The host adds them once with
/// `cx.bind_keys(video_controls::key_bindings())`.
#[must_use]
pub fn key_bindings() -> Vec<KeyBinding> {
    let at = Some(WHERE);
    vec![
        KeyBinding::new("space", TogglePlay, at),
        KeyBinding::new("left", SeekBack, at),
        KeyBinding::new("right", SeekForward, at),
        KeyBinding::new("up", VolumeUp, at),
        KeyBinding::new("down", VolumeDown, at),
        KeyBinding::new("m", ToggleMute, at),
        KeyBinding::new("f", ToggleFullscreen, at),
        KeyBinding::new("escape", LeaveFullscreen, at),
        KeyBinding::new("shift-n", NextEpisode, at),
        KeyBinding::new(HIDE_KEY, HidePointer, at),
    ]
}

/// Whether `keystroke` is the one [`hide_pointer`] dispatches: no
/// activity of the user's.
#[must_use]
pub fn is_hide_key(keystroke: &Keystroke) -> bool {
    keystroke.key == HIDE_KEY && !keystroke.modifiers.modified()
}

/// Hides the pointer until it next moves.
///
/// GPUI 0.3 has no call for it. It does hide the pointer itself after an
/// action that a key binding dispatched (`CursorHideMode`'s default), and
/// shows it again at the next motion, so this dispatches the keystroke
/// bound to [`HidePointer`], which the root handles by doing nothing.
/// Only an action handled while the last input was a key hides the
/// pointer, so nothing happens when focus is in a text field (the
/// binding does not apply there) or video does not play.
///
/// Rejected:
/// - a pointer of our own on the video crate's Wayland connection, set to
///   no cursor: it needs the seat's enter serial, and GPUI would not know
///   the pointer is hidden, so it would never show it again on motion;
/// - a cursor style with no image: GPUI 0.3's `CursorStyle` has none.
pub fn hide_pointer(window: &mut Window, cx: &mut gpui::App) {
    if let Ok(key) = Keystroke::parse(HIDE_KEY) {
        window.dispatch_keystroke(key, cx);
    }
}

/// How long the bar stays without pointer motion or a key, while the
/// video plays.
pub const HIDE_AFTER: Duration = Duration::from_millis(2500);
/// How long the bar takes to fade in or out.
pub const FADE: Duration = Duration::from_millis(180);

/// When the bar over the video shows: a pure clock, the root's timer
/// asks it when to look again ([`AutoHide::due`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoHide {
    /// The last activity, or the moment a hold ended.
    last: Instant,
    hidden: bool,
    /// Something keeps it shown: paused, the pointer on the bar, a menu
    /// open.
    held: bool,
    /// Bumped each time it shows or hides: the fade's key.
    changes: u32,
}

impl AutoHide {
    /// Shown, as of `now`.
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self {
            last: now,
            hidden: false,
            held: false,
            changes: 0,
        }
    }

    /// Whether the bar is hidden.
    #[must_use]
    pub fn hidden(&self) -> bool {
        self.hidden
    }

    /// How many times it has shown or hidden.
    #[must_use]
    pub fn changes(&self) -> u32 {
        self.changes
    }

    /// Pointer motion, a key or a click at `now`: shown, and the wait
    /// starts again. Whether it was hidden.
    pub fn wake(&mut self, now: Instant) -> bool {
        self.last = now;
        self.show()
    }

    /// Whether something keeps the bar shown at `now`. A hold shows it;
    /// when one ends, the wait starts again from then. Whether it was
    /// hidden.
    pub fn hold(&mut self, held: bool, now: Instant) -> bool {
        if held == self.held {
            return false;
        }
        self.held = held;
        self.last = now;
        held && self.show()
    }

    /// When the bar is due to hide, while it shows and nothing holds it.
    #[must_use]
    pub fn due(&self) -> Option<Instant> {
        (!self.hidden && !self.held).then(|| self.last + HIDE_AFTER)
    }

    /// The clock at `now`: whether the bar hid just now.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.due().is_some_and(|due| now >= due) {
            self.hidden = true;
            self.changes = self.changes.wrapping_add(1);
            true
        } else {
            false
        }
    }

    fn show(&mut self) -> bool {
        let was = self.hidden;
        if was {
            self.hidden = false;
            self.changes = self.changes.wrapping_add(1);
        }
        was
    }
}

/// The volume `by` steps from `volume`, held to `0..=MAX_VOLUME`.
#[must_use]
pub fn step_volume(volume: f64, by: i32) -> u8 {
    let to =
        (volume.round() + f64::from(by) * f64::from(VOLUME_STEP)).clamp(0.0, f64::from(MAX_VOLUME));
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=100"
    )]
    let to = to as u8;
    to
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui::{KeyBindingContextPredicate, KeyContext, Keystroke};

    use super::{AutoHide, HIDE_AFTER, MAX_VOLUME, WHERE, is_hide_key, key_bindings, step_volume};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_bar_hides_after_a_quiet_spell_and_shows_on_activity() {
        let t0 = Instant::now();
        let mut a = AutoHide::new(t0);
        assert_eq!(a.due(), Some(t0 + HIDE_AFTER));
        assert!(!a.tick(t0 + ms(2499)), "not yet");
        // Motion at 2 s starts the wait again.
        assert!(!a.wake(t0 + ms(2000)));
        assert!(!a.tick(t0 + HIDE_AFTER), "the wait started again");
        assert!(a.tick(t0 + ms(2000) + HIDE_AFTER));
        assert!(a.hidden());
        assert_eq!(a.due(), None, "nothing to wait for while hidden");
        assert!(!a.tick(t0 + ms(9000)), "hides once");
        // Any activity shows it.
        assert!(a.wake(t0 + ms(9000)));
        assert!(!a.hidden());
        assert_eq!(a.changes(), 2, "a hide and a show");
    }

    #[test]
    fn a_hold_keeps_the_bar_and_its_end_starts_the_wait_again() {
        let t0 = Instant::now();
        let mut a = AutoHide::new(t0);
        // Paused (or the pointer on the bar, or a menu open).
        assert!(!a.hold(true, t0 + ms(100)));
        assert_eq!(a.due(), None);
        assert!(!a.tick(t0 + ms(60_000)), "never hides while held");
        // Playing again: a whole wait from then.
        a.hold(false, t0 + ms(60_000));
        assert_eq!(a.due(), Some(t0 + ms(60_000) + HIDE_AFTER));
        assert!(a.tick(t0 + ms(60_000) + HIDE_AFTER));
        // A pause while hidden shows it again.
        assert!(a.hold(true, t0 + ms(70_000)));
        assert!(!a.hidden());
        // The same hold again changes nothing.
        assert!(!a.hold(true, t0 + ms(80_000)));
    }

    fn contexts(names: &[&str]) -> Vec<KeyContext> {
        names
            .iter()
            .map(|n| KeyContext::parse(n).unwrap())
            .collect()
    }

    #[test]
    fn the_keys_apply_in_the_video_context_and_not_in_a_field_or_menu() {
        let predicate = KeyBindingContextPredicate::parse(WHERE).unwrap();
        // As GPUI matches a binding: at any depth of the focus's path.
        let applies = |names: &[&str]| predicate.depth_of(&contexts(names)).is_some();
        assert!(applies(&["shell video"]));
        assert!(applies(&["shell video", "Bar"]));
        assert!(!applies(&["shell"]), "no video, no keys");
        for inside in [
            "TextField",
            "TextArea",
            "Select",
            "MultiSelect",
            "ReaderView",
        ] {
            assert!(
                !applies(&["shell video", inside]),
                "{inside} keeps its keys"
            );
        }
    }

    #[test]
    fn each_key_is_bound_to_its_action() {
        let bindings = key_bindings();
        let action = |key: &'static str| {
            let stroke = Keystroke::parse(key).unwrap();
            bindings
                .iter()
                .find(|b| b.match_keystrokes(std::slice::from_ref(&stroke)) == Some(false))
                .map(|b| b.action().name())
        };
        assert_eq!(action("space"), Some("video::TogglePlay"));
        assert_eq!(action("left"), Some("video::SeekBack"));
        assert_eq!(action("right"), Some("video::SeekForward"));
        assert_eq!(action("up"), Some("video::VolumeUp"));
        assert_eq!(action("down"), Some("video::VolumeDown"));
        assert_eq!(action("m"), Some("video::ToggleMute"));
        assert_eq!(action("f"), Some("video::ToggleFullscreen"));
        assert_eq!(action("escape"), Some("video::LeaveFullscreen"));
        assert_eq!(action("shift-n"), Some("video::NextEpisode"));
        assert_eq!(action("n"), None, "only with Shift");
        assert_eq!(action("ctrl-k"), None, "search keeps its key");
        assert!(is_hide_key(&Keystroke::parse("f35").unwrap()));
        assert!(!is_hide_key(&Keystroke::parse("f").unwrap()));
    }

    #[test]
    fn volume_steps_stay_in_range() {
        assert_eq!(step_volume(50.0, 1), 55);
        assert_eq!(step_volume(52.4, -1), 47);
        assert_eq!(step_volume(98.0, 1), MAX_VOLUME);
        assert_eq!(step_volume(120.0, 1), MAX_VOLUME, "mpv's own 130 is held");
        assert_eq!(step_volume(3.0, -1), 0);
    }
}
