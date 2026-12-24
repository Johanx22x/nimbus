<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0037: The mini player floats, its video above GPUI's surface

- **Status:** Accepted: the maintainer's decision, 2026-12-23, under the
  owner's M4 delegation. It replaces this ADR's first decision of the
  same day, a band between the page and the bar. The owner reviews it
  with the pull request.
- **Date:** 2026-12-23
- **Type:** Two-way door. The layout is one module
  (`crates/app/src/ui/mini_player.rs`) and a few lines of the root; the
  stacking is one request of the `video` crate.

## Context

While a file plays in the window (ADR 0035), the video takes the whole
content column, so the user cannot browse. The mini player shrinks it
to a box at the bottom right of the column, about 360 px wide at 16:9,
that stays while the user moves between pages.

The video is a subsurface below GPUI's surface, and it shows only through
a hole: where GPUI paints nothing at all. GPUI 0.3 can leave a hole only
where nothing is painted, and has no way to clear what an element
painted earlier. A page under a floating box paints its cards and text
into the hole and covers the video.

## Criteria

These were set before the options were compared.

1. The video is never covered by a page, on any page.
2. The page keeps all its room: the box floats over it.
3. No frame shows the page over the video where the box is, nor the
   video through the page, entering or leaving the box.
4. ADR 0035's safety rules hold: `unsafe` only in `video/src/ffi.rs`, no
   request that can be a fatal protocol error, the state's lock before
   the Wayland lock, the readiness check and the watchdog unchanged.
5. No GPUI patch.

## Alternatives

- **Do nothing.** The column stays the video's while it plays. This is
  what the owner reported as a bug.
- **A box over the page, below GPUI's surface, with a hole there.** The
  page paints into the hole. Fails criterion 1.
- **The same, with the page clipped out of the box.** GPUI's content
  masks are rectangles, a rectangle less a box is not one, and an element
  is painted once a frame. Fails criterion 1, or 5.
- **A band of its own between the page and the bar**, the box at its
  right, the subsurface below as in the full view. It met criteria 1, 3,
  4 and 5, and was this ADR's first decision. But the page lost the
  band's 234 px of height on every page and the band's left was empty.
  Fails criterion 2; the owner wants a box to browse with.
- **The subsurface above GPUI's surface while in the box** (chosen).

## Decision

- **The stacking.** `video::Stack` is `Below` or `Above`, and
  `VideoSurface::place_stacked(rect, stack, scale)` places the video
  with it; `place` is `Below`.
  - A change of stacking is a geometry change for the machine: one
    batch, in sync mode when a frame is on screen, the stacking before
    the position. `place_above` and `place_below` are pending state that
    the compositor applies with GPUI's next commit, as the position.
  - The app calls it while drawing the frame that cuts the full view's
    hole or stops cutting it, so both change in the compositor's one
    commit of GPUI's surface.
  - The sibling is always GPUI's surface, the parent, which the protocol
    allows: never `bad_surface`. No `unsafe` code and no new lock.
- **In the box.** No hole and no transparent window: the video covers the
  page where it sits, and GPUI's black is under it. GPUI draws the box's
  card around the video: a light shadow, and a strip of buttons under
  the video (Play or Pause, Expand, Close), never over it. The
  subsurface's input region is empty since ADR 0035, so a click on the
  video reaches GPUI's card and expands.
- **The mode.** `MiniPlayer` in the root: full or mini, while video plays
  in the window. The bar's button (the one left of Stop) toggles it.
  Asking for a page (sidebar, search, Back, Forward) while the video is
  full moves it to the box. When no video plays in the window the mode
  goes back to full, so the next one starts full.
- **Size.** The box keeps 360 px wide while the column has room for it
  and its 16 px margins. Narrower, it shrinks, down to 240 px, and the
  video is never taller than 40 % of the window. Under 600 px of window
  width it is a strip as wide as the column, just above the bar.
- With mpv in its own window, or with no helper, there is no mini mode.
  The button stays mpv's small-window toggle there.
- The undo line moves to the top of the column while the box shows, as
  it does for the mini reader.

### Overlays over the box

Above GPUI, the video would cover any overlay that reaches the box. Each
overlay says where it is as it is laid out (`mini_player::over_video`):
modals and the palette through `focus_trap`, as the whole window, since
their backdrop covers it; the Now playing bar's track menus and every
tooltip by their own bounds. The box decides while it paints, after
every overlay of the frame, deferred menus and the tooltip included, has
been laid out, and before GPUI commits. While one meets the box, the
video is placed at an empty rectangle through the normal path, the black
card shows, and the overlay draws over it.

A cached page reuses its layout, so a modal in one says so only on the
frames the page is drawn. A modal drawn in the frame before
(`FocusHandle::is_rendered`) therefore also hides the video, and one
more frame is asked for, once, in case it was the last.

Rejected: hiding the video while any overlay at all is open, whatever
its place, which blanks the box for a tooltip across the window; and
reading GPUI's own deferred and tooltip lists, which it does not
expose. Not covered: the menus of selects inside a cached page. Their
mark would be gone on every frame that reuses the page, and the video
would flicker, so they are not marked. The box sits in the column's
corner, away from them; a page's menu that reaches it is drawn under the
video.


- ADR 0035's "placed below it" now holds in the full view only, and its
  transparency rule reads "while a frame shows in the full view's hole".
- With the bar's controls over the video (player controls, M4): in the
  full view the bar floats over the video's foot and hides while it
  plays undisturbed; in the box the bar sits under the page and never
  hides. The video's keys (space, the arrows, m, f) work in both.
  Fullscreen from the box expands the video first; going to the box
  leaves the fullscreen the video asked for. The bar's order is audio,
  subtitles, volume, Stop, mini player, fullscreen.
- In the box the video is above everything GPUI draws: a dialog, the
  palette or a tooltip that reaches the box's corner is under the video
  there.
- The end-to-end test `qa_mini_player_floats_resizes_and_expands`
  (`crates/app/tests/in_window_qa.rs`) runs in the headless compositor
  at scales 1 and 1.25. It checks that the video fills the box, that
  none of it is outside, and that the page shows beside and above the
  box. It checks the strip of buttons under it and the bar. It
  classifies every capture while entering and leaving the box, 14 of
  them at delays from 0 to 90 ms, as one view or the other, whole. A
  click on the video, through the compositor's virtual pointer,
  expands. Every change of size or stacking is a sync hold that never
  times out.

## What would reopen it

- GPUI gains a way to clear a region of what a page painted: the box
  could then stay below, through a hole, with its buttons over the
  video.
- A compositor that does not apply a subsurface's stacking with the
  parent's commit, as the protocol says. The transition would then show
  one wrong frame, and the band would be the fallback.
