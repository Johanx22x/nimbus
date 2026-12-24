// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The root while video plays in the window (ADR 0035): the video takes
//! the whole content column, and the Now playing bar floats over its
//! foot.
//!
//! - The video is a subsurface below GPUI's surface, seen through a hole
//!   in what GPUI paints. The bar is GPUI's own drawing, opaque, over
//!   the hole: the compositor blends GPUI's surface over the subsurface,
//!   so the bar shows over the video wherever GPUI paints it.
//! - The bar fades out while the video plays undisturbed, and the pointer
//!   hides with it over the video ([`video_controls::AutoHide`]).
//! - The keys, double-click and the scroll wheel drive the player
//!   ([`video_controls`]).
//! - Fullscreen makes the window fullscreen with only the video and the
//!   bar; the sidebar is hidden. Leaving the full view, for the mini
//!   player's box or because the video ended, leaves the fullscreen the
//!   video asked for. From the box, fullscreen expands the video first.
//! - In the box (ADR 0037) the bar stays under the page and never hides;
//!   the keys still drive the player.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, ClickEvent, Context, ElementId,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseDownEvent, MouseMoveEvent,
    ParentElement as _, Pixels, Point, ScrollEvent, StatefulInteractiveElement as _, Styled as _,
    Task, Window, div, prelude::FluentBuilder as _, px,
};

use super::AppRoot;
use crate::ui::video_controls::{
    self, FADE, HidePointer, LeaveFullscreen, NextEpisode, SEEK_STEP, SeekBack, SeekForward,
    ToggleFullscreen, ToggleMute, TogglePlay, VolumeDown, VolumeUp,
};

/// How far the wheel scrolls for one volume step.
const WHEEL_STEP: f32 = 20.0;

/// What the root keeps about video in the window between frames.
pub(super) struct VideoChrome {
    /// When the bar hides.
    pub(super) auto: video_controls::AutoHide,
    /// The timer that hides it, and when it is due.
    timer: Option<(Instant, Task<()>)>,
    /// Where the video area was in the last frame.
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Where the pointer last was: GPUI may repeat a motion event in
    /// place, which is not the user's.
    pointer: Option<Point<Pixels>>,
    /// The wheel's travel not yet a volume step.
    wheel: f32,
    /// The window is fullscreen because the video asked.
    fullscreen: bool,
}

impl VideoChrome {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            auto: video_controls::AutoHide::new(now),
            timer: None,
            area: Rc::default(),
            pointer: None,
            wheel: 0.0,
            fullscreen: false,
        }
    }
}

impl AppRoot {
    /// The video's actions, on the root. They apply only in the video's
    /// key context, which the root has only while video plays in the
    /// window.
    pub(super) fn video_actions(
        root: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        root.on_action(cx.listener(|this, _: &TogglePlay, _, cx| {
            this.now_playing.read(cx).toggle_play(cx);
        }))
        .on_action(cx.listener(|this, _: &SeekBack, _, cx| {
            this.now_playing
                .update(cx, |b, cx| b.seek_by(-SEEK_STEP, cx));
        }))
        .on_action(cx.listener(|this, _: &SeekForward, _, cx| {
            this.now_playing
                .update(cx, |b, cx| b.seek_by(SEEK_STEP, cx));
        }))
        .on_action(cx.listener(|this, _: &VolumeUp, _, cx| {
            this.now_playing.update(cx, |b, cx| b.volume_by(1, cx));
        }))
        .on_action(cx.listener(|this, _: &VolumeDown, _, cx| {
            this.now_playing.update(cx, |b, cx| b.volume_by(-1, cx));
        }))
        .on_action(cx.listener(|this, _: &ToggleMute, _, cx| {
            this.now_playing
                .update(cx, crate::ui::now_playing::NowPlayingBar::toggle_mute);
        }))
        .on_action(cx.listener(|this, _: &NextEpisode, _, cx| {
            this.now_playing
                .update(cx, crate::ui::now_playing::NowPlayingBar::play_next);
        }))
        .on_action(cx.listener(|this, _: &ToggleFullscreen, window, cx| {
            this.toggle_video_fullscreen(window, cx);
        }))
        .on_action(cx.listener(|_, _: &LeaveFullscreen, window, cx| {
            if window.is_fullscreen() {
                window.toggle_fullscreen();
                cx.notify();
            } else {
                // Escape's other uses, such as closing the reader.
                cx.propagate();
            }
        }))
        // Dispatched only to hide the pointer: GPUI hides it after an
        // action a key dispatched (`video_controls::hide_pointer`).
        .on_action(|_: &HidePointer, _, _| {})
    }

    /// The window fullscreen with only the video, or back. From the mini
    /// player's box the video expands first, then goes fullscreen.
    pub(super) fn toggle_video_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.video(cx).is_none() {
            return;
        }
        if self.mini.mode() == crate::ui::mini_player::Mode::Mini {
            self.mini.expand();
            cx.notify();
            if window.is_fullscreen() {
                // Already fullscreen, by the user's own doing: expanding
                // is all that is left.
                return;
            }
        }
        self.chrome.fullscreen = !window.is_fullscreen();
        window.toggle_fullscreen();
        cx.notify();
    }

    /// Follows the full view of video in the window starting or ending,
    /// once a frame: the bar's overlay, the timer that hides it, and
    /// leaving the fullscreen the video asked for once the video ends or
    /// goes to the mini player's box. Whether the window is fullscreen
    /// for the video.
    pub(super) fn follow_video(
        &mut self,
        in_window: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let now = cx.background_executor().now();
        if !in_window {
            if std::mem::take(&mut self.chrome.fullscreen) && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            self.chrome.auto = video_controls::AutoHide::new(now);
            self.chrome.timer = None;
            self.now_playing
                .update(cx, |b, _| b.set_overlay(false, false));
            return false;
        }
        let fullscreen = window.is_fullscreen();
        let paused = self
            .services
            .read(cx)
            .now_playing()
            .is_none_or(|n| n.snapshot.paused);
        let held = paused || self.now_playing.read(cx).pinned(cx);
        self.chrome.auto.hold(held, now);
        self.schedule_hide(window, cx);
        self.now_playing
            .update(cx, |b, _| b.set_overlay(true, fullscreen));
        fullscreen
    }

    /// Starts the timer that hides the bar, when it is due and none
    /// waits for that moment yet.
    fn schedule_hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let due = self.chrome.auto.due();
        if self.chrome.timer.as_ref().map(|(at, _)| *at) == due {
            return;
        }
        self.chrome.timer = due.map(|due| {
            let wait = due.saturating_duration_since(cx.background_executor().now());
            let task = cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let hid = this.update_in(cx, |this, window, cx| {
                    this.chrome.timer = None;
                    let now = cx.background_executor().now();
                    let hid = this.chrome.auto.tick(now);
                    if hid {
                        cx.notify();
                    }
                    // Activity since moved the moment on.
                    this.schedule_hide(window, cx);
                    hid && this.pointer_over_video(window)
                });
                if matches!(hid, Ok(true)) {
                    // Outside the root's update: the action it dispatches
                    // is the root's.
                    let _ = cx.update(video_controls::hide_pointer);
                }
            });
            (due, task)
        });
    }

    fn pointer_over_video(&self, window: &Window) -> bool {
        self.chrome
            .area
            .get()
            .is_some_and(|area| area.contains(&window.mouse_position()))
    }

    /// Activity: the bar shows, and its wait starts again.
    fn wake(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        if self.chrome.auto.wake(now) {
            cx.notify();
        }
    }

    /// The pointer moved to `at`.
    fn pointer_moved(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        if self.chrome.pointer.replace(at) != Some(at) {
            self.wake(cx);
        }
    }

    /// The wheel over the video: the volume, a step per notch.
    fn scrolled(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        self.wake(cx);
        self.chrome.wheel += f32::from(event.delta.pixel_delta(px(WHEEL_STEP)).y);
        let steps = (self.chrome.wheel / WHEEL_STEP).trunc();
        if steps != 0.0 {
            self.chrome.wheel -= steps * WHEEL_STEP;
            #[expect(clippy::cast_possible_truncation, reason = "a few notches")]
            let steps = steps as i32;
            self.now_playing.update(cx, |b, cx| b.volume_by(steps, cx));
        }
    }

    /// Listens, over the whole window, for what counts as activity: any
    /// motion, a press, a key. Only while video plays in the window.
    pub(super) fn video_activity(
        root: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let this = cx.entity().downgrade();
        root.capture_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
            if !video_controls::is_hide_key(&e.keystroke) {
                this.wake(cx);
            }
        }))
        .child(
            gpui::canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    let moved = this.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Capture {
                            let _ = moved.update(cx, |this, cx| this.pointer_moved(e.position, cx));
                        }
                    });
                    let pressed = this.clone();
                    window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Capture {
                            let _ = pressed.update(cx, AppRoot::wake);
                        }
                    });
                },
            )
            .absolute()
            .size_0(),
        )
    }

    /// The video area, with the bar floating over its foot.
    pub(super) fn video_column(&self, area: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let bounds = self.chrome.area.clone();
        div()
            .id("video")
            .debug_selector(|| "video".into())
            .relative()
            .size_full()
            .on_click(cx.listener(|this, e: &ClickEvent, window, cx| {
                if e.click_count() == 2 {
                    this.toggle_video_fullscreen(window, cx);
                }
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| this.scrolled(e, cx)))
            .child(
                gpui::canvas(move |b, _, _| bounds.set(Some(b)), |_, (), _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(area)
            .child(self.video_bar(cx))
            .into_any_element()
    }

    /// The bar over the video, faded in or out.
    fn video_bar(&self, cx: &App) -> AnyElement {
        let hidden = self.chrome.auto.hidden();
        let bar = div()
            .debug_selector(|| "video-bar".into())
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .child(self.now_playing.clone());
        if cx.reduce_motion() {
            return bar.when(hidden, |b| b.opacity(0.0)).into_any_element();
        }
        let key =
            ElementId::NamedInteger("video-bar".into(), u64::from(self.chrome.auto.changes()));
        bar.with_animation(key, Animation::new(FADE), move |b, t| {
            b.opacity(if hidden { 1.0 - t } else { t })
        })
        .into_any_element()
    }

    /// Whether the bar over the video is hidden.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn video_bar_hidden(&self) -> bool {
        self.chrome.auto.hidden()
    }
}
