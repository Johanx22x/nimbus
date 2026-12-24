<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0037: The mini player sits in a band of its own

- **Status:** Accepted: the maintainer's decision, 2026-12-23, under the
  owner's M4 delegation. The owner reviews it with the pull request.
- **Date:** 2026-12-23
- **Type:** Two-way door. The layout is one module
  (`crates/app/src/ui/mini_player.rs`) and a few lines of the root.

## Context

While a file plays in the window (ADR 0035), the video takes the whole
content column, so the user cannot browse. The mini player shrinks it
to a box at the bottom right of the column, about 360 px wide at 16:9,
that stays while the user moves between pages.

The video is a subsurface below GPUI's surface. It shows only where
GPUI paints nothing at all: the hole. GPUI 0.3 can leave a hole only
where nothing is painted, and has no way to clear what an element
painted earlier. The root already paints its own background around the
hole. But a page under a floating box would paint its cards and text
into the hole and cover the video.

## Criteria

These were set before the options were compared.

1. The video is never covered by a page, on any page.
2. ADR 0035's rules hold: one hole, the transparent window only while
   a frame shows, `place(Rect::default())` when the area is not drawn,
   and every geometry change through the sync hold.
3. No change to the `video` crate or to GPUI.
4. The page stays usable: nothing of it is hidden for good behind the
   box.

## Alternatives

- **Do nothing.** The column stays the video's while it plays. This is
  what the owner reported as a bug.
- **A box floating over the page, with the hole cut there.** The page
  paints into the hole and covers the video. Fails criterion 1.
- **A floating box, with the page clipped out of it.** GPUI's content
  masks are rectangles, and a rectangle less a box is not one. Drawing
  the page twice under two masks is not possible: an element is
  painted once a frame. Fails criterion 1, or needs a GPUI patch
  (criterion 3).
- **The subsurface above GPUI's surface while in the box.** No hole is
  needed and the box can float. But the box's buttons, drawn by GPUI,
  would then be under the video, and the crate's placement, the
  transparency rule and the watchdog's reasoning all assume the
  subsurface is below. Fails criteria 2 and 3.
- **A band of its own** (chosen). In mini mode the content column is the
  page, then a band as tall as the box and its margins, then the Now
  playing bar. The box is at the band's right, and the page is laid out
  above the band, so nothing of the page is under it.

## Decision

- The mode is `MiniPlayer` in the root: full or mini, while video plays
  in the window. The bar's button (the one left of Stop) toggles it.
  Asking for a page (sidebar, search, Back, Forward) while the video is
  full moves it to the box. Clicking the box or Expand gives the column
  back to the video, and Close stops playing. When no video plays in the
  window, the mode goes back to full, so the next one starts full.
- The box is the same video area as the full view, only smaller. So the
  subsurface is placed at the box with `VideoSurface::place`, a change of
  size is a sync hold, and GPUI cuts the one hole there. The box paints
  no background of its own: the area paints its black around the hole.
- The box keeps 360 px wide while the column has room for it and its
  16 px margins. Narrower, it shrinks, down to 240 px, and it is never
  taller than 40 % of the window. Under 600 px of window width it is a
  strip as wide as the column, just above the bar.
- Play or pause, Expand and Close show while the pointer is over the
  box.
- With mpv in its own window, or with no helper, there is no mini mode.
  The button then stays mpv's small-window toggle, which works there,
  rather than being hidden.
- The undo line moves to the top of the column while the box shows, as
  it does for the mini reader.

## Consequences

- In mini mode the page is shorter by the band's height (234 px with the
  default box) and the band's left is empty background.
- The end-to-end test `qa_mini_player_shrinks_resizes_and_expands`
  (`crates/app/tests/in_window_qa.rs`) checks in the headless compositor
  that the video fills the box and nothing of it shows outside. It also
  checks that the page, the band and the bar are GPUI's own pixels, and
  that each resize and each change of mode is a sync hold that never
  times out.

## What would reopen it

- GPUI gains a way to clear, or to exclude from, a region of what the
  page painted. The box could then float over the page.
- The owner wants a floating box enough to move the subsurface above
  GPUI's surface in mini mode, with the buttons outside the video.
