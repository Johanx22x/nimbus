# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# English UI strings. Every id here must exist in every other locale (a test
# checks it). Write { -app-name } for the product name, never the name.

window-title = { -app-name }

## Navigation

nav-back = Back
nav-library = Library
nav-settings = Settings
nav-account = Account

## Library

library-title = Library
library-works = { $count ->
    [one] 1 work
   *[other] { $count } works
}
library-empty = Nothing here yet.
library-scanning = Looking for new files…
media-anime = Anime
media-manga = Manga
kind-anime = ANIME
kind-manga = MANGA
lists-status = Status
lists-mine = My lists
lists-new = ＋ New list
status-current-anime = Watching
status-current-manga = Reading
status-planning = Planning
status-paused = Paused
status-completed = Completed
status-dropped = Dropped
status-repeating-anime = Rewatching
status-repeating-manga = Rereading
filter-all = All
filter-on-disk = On disk
filter-tracker-only = Tracker only
progress-chapters = Ch. { $done }
progress-chapters-of = Ch. { $done } of { $total }
progress-episodes = Ep. { $done }
progress-episodes-of = Ep. { $done } of { $total }
back-to-library-list = Library · { $list }

## Sync

sync-waiting = { $count ->
    [one] 1 change waiting to sync
   *[other] { $count } changes waiting to sync
}
sync-refused = { $count ->
    [one] 1 change the tracker refused
   *[other] { $count } changes the tracker refused
}
sync-expired = Sign in again to sync

## Work detail

work-missing = This work is no longer in the library.
work-continue = Continue · { $line }
work-status = Status: { $status }
work-score = Score: { $score }
work-in-lists = In lists
work-add-to-list = ＋ Add to list
work-read = { $done } / { $total } chapters read
work-watched = { $done } / { $total } episodes watched
work-on-disk = { $count ->
    [one] 1 chapter on disk
   *[other] { $count } chapters on disk
}
work-chapters = Chapters
work-episodes = Episodes
work-chapter = Chapter { $number }
work-volume = Volume { $number }
work-episode = Episode { $number }
work-read-of = { $done } of { $total }
work-page = Page { $page }
work-nothing-on-disk = No chapters on disk. Add the folder that holds them in Settings.
work-no-episodes = No episodes to show.
remote-work-loading = Loading from the tracker…
remote-work-not-in-lists = Not in your lists yet
remote-work-synopsis = Synopsis
remote-work-hidden = This work is not shown here.
remote-work-not-found = The tracker has no such work.
remote-work-offline = The tracker could not be reached.
remote-work-retry = Try again
remote-work-unavailable = Work pages need a tracker.
remote-work-failed = This work could not be loaded.
release-finished = Finished
release-releasing = Releasing
release-upcoming = Not yet released
release-cancelled = Cancelled
release-hiatus = On hiatus
meta-episodes = { $count ->
    [one] 1 episode
   *[other] { $count } episodes
}
meta-volumes = { $count ->
    [one] 1 volume
   *[other] { $count } volumes
}
meta-chapters = { $count ->
    [one] 1 chapter
   *[other] { $count } chapters
}

## Lists

list-new-title = New list
list-add-title = Add to list
list-name-note = Name, shown on your tracker too
list-name-placeholder = Weekend reads
list-check = Review
list-checking = Checking with your tracker…
list-review-note = This is exactly what will be sent. Nothing has changed yet.
list-review-backup = Your lists are backed up before the first change.
list-confirm = Confirm
list-applying = Sending…
list-pick-note = Pick a list
list-pick-none = This work is already in all your lists.
list-error-signed-out = Sign in to change your lists.
list-error-expired = Your sign-in has expired. Sign in again to change your lists.
list-error-offline = Your tracker cannot be reached. Try again later.
list-error-exists = A list with this name already exists.
list-error-invalid-name = Use 1 to 64 characters, with no spaces at either end.
list-error-backup = Your lists could not be backed up, so nothing was sent.
list-error-account = The tracker answered for a different account, so nothing was sent.
list-error-unexpected = The tracker changed something else too. Check your lists there.
list-error-changed = Your lists changed on the tracker since this was checked. Review it again.
list-error-other = It did not work: { $detail }
dialog-cancel = Cancel
dialog-back = Back

## Reader

reader-title = Reader
reader-page = Page { $number }

## Reader view

reader-close = Close
reader-close-glyph = ×
reader-dock = Dock
reader-mini = Mini
reader-expand = Full view
reader-mode-single = Single
reader-mode-spread = Two pages
reader-mode-webtoon = Strip
reader-fit-width = Fit width
reader-fit-height = Fit height
reader-fit-original = Original
reader-left-glyph = ‹
reader-right-glyph = ›
reader-page-of = { $page } / { $count }
reader-pages-of = { $first }–{ $last } / { $count }
reader-loading = Loading page…
reader-error-title = Page { $number } cannot be shown
reader-error-missing = The book has no such page.
reader-error-too-large = The page is larger than the reader allows.
reader-error-unsupported = The page is in a format the reader does not support.
reader-error-damaged = The page data is damaged.
reader-error-unreadable = The file could not be read.
reader-error-hint = The other pages can still be read.
reader-retry = Try again
reader-empty = This book has no pages.
reader-skipped = { $count ->
    [one] One file in this folder was skipped.
   *[other] { $count } files in this folder were skipped.
}

## Settings

settings-title = Settings
settings-language = Language
choice-system = System default
language-en = English
language-es = Español

## Login

login-title = Tracker account
login-idle = No sign-in is in progress.
login-link-received = A sign-in link arrived. It will be checked once tracker login is built.
login-discard = Discard

## Notices

notice-dismiss = Dismiss
notice-link-rejected = A link was refused: { $reason }
link-error-too-long = it is too long.
link-error-bad-character = it contains spaces or control characters.
link-error-wrong-scheme = it is not one of this app's links.
link-error-unknown-host = it points to something this app does not handle.
link-error-unexpected-path = it has an unexpected path.

## Home

nav-home = Home
nav-schedule = Schedule
nav-search = Search
nav-search-keys = Ctrl K
spotlight-airs-today = Episode { $episode } airs today at { $time }
spotlight-behind = { $count ->
    [one] You are one episode behind
   *[other] You are { $count } episodes behind
}
spotlight-new-chapters = { $count ->
    [one] 1 new chapter
   *[other] { $count } new chapters
}
spotlight-next-episode = Up next: episode { $number }
spotlight-next-chapter = Up next: chapter { $number }
spotlight-continue = Continue
spotlight-details = Details
home-week = This week
home-week-open = Open schedule
home-week-nothing = Nothing airs
home-week-episode = Ep. { $episode } · { $time }
home-today = Today
home-recent = Recently added
home-empty = Nothing here yet. Works in your folders and lists show up here.
home-customize = Customize home
home-customize-hint = Show, hide and reorder the sections of Home.
home-customize-done = Done
home-section-spotlight = Spotlight
home-section-this-week = This week
home-section-recently-added = Recently added
home-section-shown = Shown
home-section-hidden = Hidden
home-move-up = Move up
home-move-down = Move down
weekday-mon = Mon
weekday-tue = Tue
weekday-wed = Wed
weekday-thu = Thu
weekday-fri = Fri
weekday-sat = Sat
weekday-sun = Sun
schedule-title = Schedule
schedule-placeholder = The schedule arrives with the airing times from your tracker.

## Command palette

palette-placeholder = Search your library, or type where to go…
palette-library = Your library
palette-tracker = From the tracker
palette-goto = Go to
palette-nothing = Nothing matches.
palette-searching = Searching the tracker…
palette-not-in-lists = Not in your lists yet
palette-keys = ↑ ↓ move · Enter opens · Esc closes

## Discover

nav-discover = Discover
discover-title = Discover
discover-mode-trending = Trending
discover-mode-popular = Popular this season
discover-mode-upcoming-season = Upcoming next season
discover-mode-upcoming = Upcoming
discover-mode-top = All-time top
discover-sub-trending = Most active on the tracker right now
discover-sub-popular = Most popular in { $season }
discover-sub-upcoming-season = Coming in { $season }, most awaited first
discover-sub-upcoming = Not out yet, most awaited first
discover-sub-top = Best scored of all time
discover-genre-all = All genres
discover-in-list = In your list
discover-empty = The tracker has nothing for this list.
discover-hidden = Some works are hidden by your account's content settings.
discover-offline = The tracker could not be reached.
discover-failed = This list could not be loaded.
discover-unavailable = Discover needs a tracker.
discover-retry = Try again
discover-load-more = Load more
discover-loading-more = Loading more…
discover-cap = { $count ->
    [one] Showing the first work.
   *[other] Showing the first { $count } works.
}
season-winter = Winter { $year }
season-spring = Spring { $year }
season-summer = Summer { $year }
season-fall = Fall { $year }
format-tv = TV
format-tv-short = TV short
format-movie = Movie
format-special = Special
format-ova = OVA
format-ona = ONA
format-music = Music video
format-manga = Manga
format-novel = Light novel
format-one-shot = One-shot
