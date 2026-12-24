# SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
library-empty-scanning = Looking for files in your folders…
library-empty-on-disk = No work in this list has files in your folders.
library-empty-signed-out = Sign in to bring your lists from the tracker.
card-episodes = { $count ->
    [one] 1 episode
   *[other] { $count } episodes
}
card-chapters = { $count ->
    [one] 1 chapter
   *[other] { $count } chapters
}
card-not-started = Not started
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

## Activity indicator

activity-title = Activity
activity-online = Online
activity-no-connection = No connection
activity-synced = Synced
activity-tracker = Tracker sync
activity-not-synced-yet = Not synced yet
activity-not-syncing = Not syncing
activity-signed-out = Not signed in
activity-no-tracker = No tracker set up
activity-syncing = Syncing
activity-reading-lists = Reading your lists
activity-to-tracker = { $count ->
    [one] 1 change to your tracker
   *[other] { $count } changes to your tracker
}
activity-offline = Offline
activity-later = { $count ->
    [one] 1 change will sync later
   *[other] { $count } changes will sync later
}
activity-nothing-waiting = Nothing waiting
activity-failed = Sync failed
activity-see-why = Click to see why
activity-downloading = Downloading { $count }
activity-ago-now = just now
activity-ago-minutes = { $count } min ago
activity-ago-hours = { $count } h ago
activity-ago-days = { $count ->
    [one] yesterday
   *[other] { $count } days ago
}
activity-retry-soon = Trying again in a moment.
activity-retry-in = { $count ->
    [one] Trying again in 1 minute.
   *[other] Trying again in { $count } minutes.
}
activity-tag-up-to-date = Up to date
activity-tag-sending = Sending { $count }
activity-tag-waiting = { $count } waiting
activity-tag-failed = Failed
activity-tag-signed-out = Signed out
activity-line-idle = Last synced { $when }. Nothing waiting.
activity-line-not-yet = No sync has finished since the app started.
activity-line-sending = { $count ->
    [one] 1 change is on its way to your tracker.
   *[other] { $count } changes are on their way to your tracker.
}
activity-line-reading = Reading your lists from your tracker.
activity-line-waiting = { $count ->
    [one] 1 change is waiting to be sent.
   *[other] { $count } changes are waiting to be sent.
}
activity-line-stopped = The last sync stopped: { $detail }.
activity-line-offline = Sent to your tracker when you are back online.
activity-line-expired = { $count ->
    [0] Your tracker session has expired. Sign in again to keep syncing.
    [one] Your tracker session has expired. Sign in again to send 1 waiting change.
   *[other] Your tracker session has expired. Sign in again to send { $count } waiting changes.
}
activity-line-refused = { $count ->
    [one] Your tracker refused 1 change. It is kept on this device and no longer sent.
   *[other] Your tracker refused { $count } changes. They are kept on this device and no longer sent.
}
activity-line-signed-out = Sign in to your tracker to sync your progress.
activity-line-no-tracker = No tracker is set up.
activity-sync-now = Sync now
activity-try-again = Try again
activity-sign-in = Sign in
activity-sign-in-again = Sign in again
activity-open-settings = Open settings
activity-see-changes = See changes
activity-needs-you = { $count ->
    [one] 1 change needs you
   *[other] { $count } changes need you
}
activity-review = Review
conflict-title = Changed in both places
conflict-this-device = This device
conflict-the-tracker = Your tracker
conflict-progress-anime = { $count ->
    [0] No episodes watched
    [one] 1 episode watched
   *[other] { $count } episodes watched
}
conflict-progress-manga = { $count ->
    [0] No chapters read
    [one] 1 chapter read
   *[other] { $count } chapters read
}
conflict-changed = Changed { $when }
conflict-changed-unknown = Changed at an unknown time
conflict-keep-device = Keep this device
conflict-entry-removal = Removal
conflict-entry-removed = Removed here
conflict-entry-changed = Changed on the tracker
conflict-entry-none = None
conflict-entry-on = On
conflict-entry-off = Off
conflict-entry-in-list = In this list
conflict-entry-not-in-list = Not in this list
conflict-keep-tracker = Keep the tracker
conflict-later = Later
conflict-removed = Removed on the tracker
activity-download-left = { $rate } · { $minutes } min left
activity-downloads = Downloads
activity-nothing-downloading = Nothing downloading.
activity-download-meta = { $rate } · { $peers ->
    [one] 1 peer
   *[other] { $peers } peers
}
activity-pause = Pause
activity-resume = Resume
activity-loading-covers = Loading covers
activity-covers-left = { $count } left

## Work detail

work-back-tooltip = Back to { $place } (Alt+←)
work-no-volume = Without a volume
work-row-on-disk = On disk
work-row-cached = Cached
work-row-find = Find releases
work-row-releases = Other releases
work-row-next-at = Next · { $time }
work-row-streaming = Streaming
work-row-streaming-at = Streaming · { $percent }%
work-play-episode = Play episode { $number }
work-continue-episode = Continue episode { $number }
work-play-failed-not-found = This episode is no longer on disk
work-play-failed-not-playable = This file cannot be played
work-play-failed-player = mpv could not play the episode
work-play-failed-store = The library could not be read
work-play-failed-stream = The episode could not be streamed
work-mpv-needed = mpv is needed to play video
work-stat-read = chapters read
work-stat-watched = episodes watched
work-stat-on-disk = { $count ->
    [one] chapter on disk
   *[other] chapters on disk
}
work-by-volume = By volume
work-all-chapters = All chapters
work-missing = This work is no longer in the library.
work-continue = Continue · { $line }
work-score = Score: { $score }
work-in-lists = In lists
work-add-to-list = ＋ Add to list
work-chapters = Chapters
work-episodes = Episodes
work-chapter = Chapter { $number }
work-volume = Volume { $number }
work-episode = Episode { $number }
work-page = Page { $page }
work-list-title = Title
work-list-aired = Aired
work-list-released = Released
work-jump-episode = Jump to episode
work-jump-chapter = Jump to chapter
work-jump-go = Go
work-range = Range
work-next-row = Next: { $number }
work-bubble-episode = Ep { $number }
work-bubble-chapter = Ch { $number }
work-nothing-on-disk = No chapters on disk. Add the folder that holds them in Settings.
work-no-episodes = No episodes to show.
work-no-chapters = No chapters or volumes to show.
remote-work-loading = Loading from the tracker…
remote-work-not-in-lists = Not in your lists yet
remote-work-add-planning = ＋ Add to Planning
remote-work-add-as = Another status
remote-work-add-signed-out = Sign in to add it to your lists.
remote-work-add-unconfirmed = Your account is not confirmed yet: the tracker could not be reached.
remote-work-add-hidden = This work cannot be added for this account.
remote-work-add-refused = The tracker did not accept it, so it is not in your lists.
remote-work-add-failed = It could not be added. Try again.
remote-work-synopsis = Synopsis
remote-work-hidden = This work is not shown here.
remote-work-not-found = The tracker has no such work.
remote-work-offline = The tracker could not be reached.
remote-work-retry = Try again
remote-work-unavailable = Work pages need a tracker.
remote-work-failed = This work could not be loaded.
release-airing = Airing
release-publishing = Publishing
remote-work-read-more = Read more
remote-work-read-less = Show less
remote-work-progress = Ep. { $count }
remote-work-progress-of = { $count } of { $total }
remote-work-tab-overview = Overview
remote-work-tab-episodes = Episodes
remote-work-tab-chapters = Chapters
remote-work-tab-characters = Characters
remote-work-tab-staff = Staff
remote-work-section-failed = This part could not be loaded.
remote-work-show-more = Show more
remote-work-view-all = View all { $count }
remote-work-tags = Tags
remote-work-show-spoilers = Show spoilers
remote-work-hide-spoilers = Hide spoilers
remote-work-related = Related works
remote-work-recommendations = If you like this
cover-row-back = Back
cover-row-on = More
remote-work-trailer = Trailer
remote-work-airs-in = Episode { $episode } airs in { $wait }
remote-work-airs-at = { $weekday } { $day } { $month } at { $time }, your time
remote-work-airs-on = Airs { $date }
remote-work-episode-of = Ep. { $episode } of { $total }
remote-work-watched-of = { $done } of { $total } watched
remote-work-read-of = { $done } of { $total } read
remote-work-state-watched = Watched
remote-work-state-read = Read
remote-work-state-next = Next
remote-work-state-not-aired = Not aired
remote-work-state-not-out = Not out
remote-work-no-episodes = The tracker does not know this work's episodes yet.
remote-work-no-chapters = The tracker does not know how many chapters this work has yet.
remote-work-no-characters = The tracker lists no characters for this work.
remote-work-no-staff = The tracker lists no staff for this work.
remote-work-episodes-of = { $count } · { $minutes } min each
remote-work-minutes-each = { $minutes } min each
remote-work-fact-format = Format
remote-work-fact-episodes = Episodes
remote-work-fact-chapters = Chapters
remote-work-fact-volumes = Volumes
remote-work-fact-status = Status
remote-work-fact-aired = Aired
remote-work-fact-published = Published
remote-work-fact-season = Season
remote-work-fact-average = Average score
remote-work-fact-mean = Mean score
remote-work-fact-popularity = Popularity
remote-work-fact-favourites = Favourites
remote-work-fact-studio = Studio
remote-work-fact-studios = Studios
remote-work-fact-producers = Producers
remote-work-fact-source = Source
remote-work-fact-genres = Genres
remote-work-fact-romaji = Romaji
remote-work-fact-english = English
remote-work-fact-native = Native
remote-work-fact-synonyms = Also known as
rank-rated-all-time = Highest rated all time
rank-popular-all-time = Most popular all time
rank-rated-in = Highest rated, { $when }
rank-popular-in = Most popular, { $when }
number-group-separator = ,
duration-days = { $count ->
    [one] 1 day
   *[other] { $count } days
}
duration-hours = { $count ->
    [one] 1 hour
   *[other] { $count } hours
}
duration-minutes = { $count ->
    [one] 1 minute
   *[other] { $count } minutes
}
source-original = Original
source-manga = Manga
source-light-novel = Light novel
source-visual-novel = Visual novel
source-video-game = Video game
source-novel = Novel
source-doujinshi = Doujinshi
source-anime = Anime
source-web-novel = Web novel
source-live-action = Live action
source-game = Game
source-comic = Comic
source-multimedia = Multimedia project
source-picture-book = Picture book
source-other = Other
relation-adaptation = Adaptation
relation-prequel = Prequel
relation-sequel = Sequel
relation-parent = Parent story
relation-side-story = Side story
relation-character = Same characters
relation-summary = Summary
relation-alternative = Alternative
relation-spin-off = Spin-off
relation-source = Source
relation-compilation = Compilation
relation-contains = Contains
relation-other = Other
character-role-main = Main
character-role-supporting = Supporting
character-role-background = Background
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
list-name-placeholder = Weekend reads
list-check = Review
list-checking = Checking with your tracker…
list-confirm = Confirm
list-applying = Sending…
list-untitled = Untitled list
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

reader-next-chapter = Next chapter ›
reader-open-failed = This chapter cannot be opened. The file may have moved or be damaged.

## Reader view

reader-close = Close
reader-dock = Dock beside the app
reader-dock-resize = Panel width
reader-mini = Shrink to a corner
reader-next = Next
reader-previous = Previous
reader-next-page = Next page
reader-mini-page = p. { $page }/{ $count }
reader-expand = Full view
reader-mode-single = Single
reader-mode-spread = Two pages
reader-mode-webtoon = Strip
reader-immersive-on = Hide the bars
reader-immersive-off = Show the bars
reader-zoom-out = Zoom out
reader-zoom-in = Zoom in
reader-zoom-percent = { $percent }%
reader-size = Size
reader-size-small = Small
reader-size-medium = Medium
reader-size-large = Large
reader-fit-page = Fit page
reader-fit-width = Fit width
reader-fit-height = Fit height
reader-fit-original = Original size (100%)
reader-page-of = Page { $page } of { $count }
reader-pages-of = Pages { $first }–{ $last } of { $count }
reader-loading = Loading page…
reader-error-title = Page { $number } cannot be shown
reader-error-missing = The book has no such page.
reader-error-too-large = The page is larger than the reader allows.
reader-error-unsupported = The page is in a format the reader does not support.
reader-error-damaged = The page data is damaged.
reader-error-unreadable = The file could not be read.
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
settings-tracker = Tracker
settings-library = Library folders
settings-repack-unsandboxed = Archives are repacked without a sandbox
settings-reader = Reader
settings-player = Player
settings-feeds = Feeds
settings-appearance = Appearance
settings-about = About and licences
settings-sync = Sync
settings-pending = { $count ->
    [0] No changes waiting
    [one] 1 change waiting
   *[other] { $count } changes waiting
}
settings-refused = { $count ->
    [one] 1 change the tracker refused
   *[other] { $count } changes the tracker refused
}
settings-last-error = Last sync error: { $detail }
settings-sync-now = Sync now
settings-cache = Saved tracker data
settings-cache-size = About { $megabytes } MB on this computer
settings-cache-clear = Clear cache
reader-mode = Layout
settings-mode-single = Single page
settings-mode-spread = Two-page spread
settings-mode-webtoon = Webtoon strip
reader-direction = Page order
reader-ltr = Left to right
reader-rtl = Right to left
reader-fit = Fit
settings-fit-page = Whole page
settings-fit-width = Width
settings-fit-height = Height
about-version = { -app-name } { $version }
about-licence = Free software under the GNU General Public License, version 3 or later.
about-no-sources = { -app-name } ships no content sources. It reads the files and feeds you add yourself.
about-third-party = Third-party software
## Library folders

folders-none = No folders yet.
folders-pick = Add folder…
folders-picker-accept = Add
folders-rescan = Rescan
folders-path-placeholder = ~/Books
folders-add = Add
folders-remove = Remove
folders-remove-confirm = Remove from library
folders-remove-warning = { $path } is no longer scanned and its works leave the library. Reading progress and unsynced changes are kept, and the files stay on disk.
folders-error-not-absolute = Type a full path, starting with / or ~/.
folders-error-not-a-folder = There is no folder there.
folders-error-already-added = That folder is in the list already.
folders-error-root = The whole disk is too much to scan. Pick the folder that holds your books.
folders-error-overlaps = That folder is inside one in the list, or holds one. Each book would be found twice.
folders-error-not-utf8 = That folder's name has characters the settings cannot store. Rename it, then add it again.
folders-error-no-picker = The system folder picker is not available. Type the path below instead.
folders-skipped = { $count ->
    [one] 1 file was skipped: it is not a chapter, or it could not be read.
   *[other] { $count } files were skipped: they are not chapters, or they could not be read.
}

## First run

first-run-brand = { -app-name }
first-run-welcome = Welcome to { -app-name }
first-run-start = Get started
first-run-folders = Your library
first-run-tracker = Your tracker
first-run-done = All set
first-run-continue = Continue
first-run-skip = Skip for now
first-run-finish = Open the library

## Login

login-title = Tracker account
login-expired = Your sign-in has expired. Connect again to keep syncing.
login-connect = Connect
login-use-code = Use a code instead
login-open-again = Open the page again
login-waiting = Finish signing in in your browser.
login-waiting-code = Paste the code your tracker shows.
login-paste-placeholder = Code or address
login-paste-submit = Sign in
login-checking = Checking with your tracker…
login-confirm-question = Sign in as { $name }?
login-saving = Saving your sign-in…
login-signing-out = Signing out…
login-signed-in = Signed in as { $name }
# Read-only: the order titles are shown in comes from the account's own settings.
login-title-language = Titles: { $language }
title-language-english = English
title-language-romaji = Romaji
title-language-native = Native
login-memory-only = No system keyring is available, so this sign-in lasts until you close the app.
login-not-saved = Not saved; an earlier sign-in may load at the next start.
login-sign-out = Sign out
login-not-connected = Not connected
login-waiting-title = Waiting for your tracker
login-unverified-title = Signed in, not checked
login-error-unavailable = Sign-in is not available: the library database or the tracker could not be opened.
login-error-no-client = This build cannot sign in this way.
login-error-random = Sign-in could not start. Try again.
login-error-timeout = The sign-in took too long. Start it again.
login-error-not-pending = A sign-in link arrived, but no sign-in was started here. It was ignored.
login-error-denied = Your tracker did not allow the sign-in.
login-error-state = This link is not from the sign-in started here. It was ignored.
login-error-bad-code = That is not a valid code.
login-error-bad-link = That is not a valid sign-in address.
login-error-refused = Your tracker did not accept this sign-in. Start it again.
login-error-offline = Your tracker cannot be reached. Try again later.
login-error-other = It did not work: { $detail }
login-error-sign-out = The system keyring could not be reached, so the saved sign-in may remain. You are signed out for now.
login-error-sign-out-forgotten = The library database could not note it either, so the app will sign in again at the next start.
login-error-nothing-stored = Signed out. No system keyring is running, so nothing was stored on this device.
login-error-sign-in-not-kept = Signed in for now, but the app could not record it: you will be signed out at the next start.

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
sidebar-collapse = Collapse sidebar
sidebar-expand = Expand sidebar
sidebar-toggle-keys = Ctrl B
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
spotlight-details = Details
spotlight-play = Play
spotlight-continue-reading = Continue reading
home-week-failed = Airing times could not be loaded. They will be read again shortly.
home-recent-open = Library
home-airing = Airing
home-airing-open = Open schedule
home-airing-episode = Ep { $episode }
home-airing-out = Ep { $episode } is out
home-airing-in-hours = in { $hours }h { $minutes }m
home-airing-in-minutes = in { $minutes }m
home-airing-ago-minutes = Aired { $minutes } min ago
home-airing-ago-hours = Aired { $hours }h ago
home-airing-tomorrow = Tomorrow { $time }
home-airing-day = { $day } { $time }
home-airing-behind = { $count } behind
home-airing-finale = Finale
home-anime-progress = Anime in progress
home-manga-progress = Manga in progress
home-show-all = Show all
home-progress-of = { $progress } / { $total }
home-progress-chapter = Ch { $progress }
home-progress-new = { $count } new
home-plus-one = +1
home-plus-one-anime = One more episode watched
home-plus-one-manga = One more chapter read
home-plus-one-done-anime = Every episode is watched
home-plus-one-done-manga = Every chapter is read
home-section-airing = Airing
home-section-anime-progress = Anime in progress
home-section-manga-progress = Manga in progress
home-trending = Trending now
home-trending-open = View all
trending-kind-anime = Anime
trending-kind-manga = Manga
home-empty-title = Nothing here yet
home-section-trending = Trending now
home-week = This week
home-week-open = Open schedule
home-week-nothing = Nothing airs
home-week-episode = Ep. { $episode } · { $time }
home-today = Today
home-recent = Recently added
home-empty = Works in your folders and lists show up here.
home-customize = Customize home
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
schedule-scope-mine = My lists
schedule-scope-all = Everything
schedule-view-week = Week
schedule-view-month = Month
schedule-today = Today
schedule-week-range = { $from } – { $until }
schedule-day-month = { $day } { $month }
schedule-day-month-year = { $day } { $month } { $year }
schedule-month-title = { $month } { $year }
schedule-episode = Episode { $episode }
schedule-aired = Aired
schedule-nothing = Nothing airs
schedule-more = +{ $count } more
schedule-loading = Loading the schedule…
schedule-error = The schedule could not be loaded.
schedule-retry = Try again
schedule-empty-mine = Nothing from your lists airs in this period.
schedule-empty-all = Nothing airs in this period.
schedule-truncated = Not every episode in this period is shown: there are too many to load.
schedule-show-everything = Show everything
schedule-sign-in = Sign in
schedule-this-week = This week
schedule-episode-of = Episode { $episode } of { $total }
schedule-in-minutes = in { $minutes } min
schedule-in-hours = in { $hours } h { $minutes } min
schedule-in-days = in { $days } d { $hours } h
schedule-premiere = Premiere
schedule-finale = Finale
schedule-legend-mine = On your lists
schedule-premieres = Premieres
schedule-premiere-at = Premiere · { $day } { $time }
schedule-premiere-add = ＋ Add to Planning
schedule-premiere-adding = Adding…
schedule-premiere-in = ✓ In { $status }
schedule-episodes = { $count ->
    [one] 1 episode
   *[other] { $count } episodes
}
schedule-format-all = All formats
schedule-needs-account-title = Your lists need an account
month-1 = January
month-2 = February
month-3 = March
month-4 = April
month-5 = May
month-6 = June
month-7 = July
month-8 = August
month-9 = September
month-10 = October
month-11 = November
month-12 = December
month-short-1 = Jan
month-short-2 = Feb
month-short-3 = Mar
month-short-4 = Apr
month-short-5 = May
month-short-6 = Jun
month-short-7 = Jul
month-short-8 = Aug
month-short-9 = Sep
month-short-10 = Oct
month-short-11 = Nov
month-short-12 = Dec

## Command palette

palette-placeholder = Search your library, or type where to go…
palette-library = Your library
palette-tracker = From the tracker
palette-goto = Go to
palette-nothing = Nothing matches.
palette-searching = Searching the tracker…
palette-not-in-lists = Not in your lists yet
## Discover

nav-discover = Discover
discover-title = Discover
discover-search = Search
discover-search-hint = Search the tracker
discover-names = Genres and tags
discover-names-genres = Genres
discover-names-tags = Tags
discover-names-filter = Filter genres and tags
discover-names-clear = Clear
discover-names-none = Nothing matches
discover-year = Year
discover-year-this = This year
discover-year-upcoming = Upcoming
discover-year-decade = { $decade }s
discover-season = Season
discover-format = Format
discover-status = Status
discover-any = Any
discover-sort = Sort
discover-add-to-list = ＋ Add to list
discover-in-lists = ✓ In your lists
discover-sort-trending = Trending
discover-sort-popularity = Popularity
discover-sort-score = Score
discover-sort-newest = Newest
discover-sort-title = Title
discover-sort-relevance = Best match
discover-caption-trending = Trending now
discover-caption-popularity = Most popular
discover-caption-score = Top rated
discover-caption-newest = Newest first
discover-caption-title = By title
discover-caption-relevance = Best matches for “{ $text }”
discover-caption-search = “{ $text }”
discover-meta-airing = airing
discover-meta-publishing = publishing
discover-meta-finished = finished
discover-meta-upcoming = not yet released
discover-meta-cancelled = cancelled
discover-meta-hiatus = on hiatus
discover-empty = The tracker has nothing for this list.
discover-empty-filtered = Nothing matches these filters.
discover-clear-filters = Clear filters
discover-hidden = Some works are hidden by your account's content settings.
discover-offline = The tracker could not be reached.
discover-failed = This list could not be loaded.
discover-unavailable = Discover needs a tracker.
discover-retry = Try again
discover-loading-more = Loading more…
discover-cap = { $count ->
    [one] Showing the first work.
   *[other] Showing the first { $count } works.
}
discover-status-manga = Publishing status
discover-more-filters = More filters
discover-advanced = Advanced filters
discover-country = Country of origin
discover-sources = Source material
discover-years = Year range
discover-episodes = Episodes
discover-duration = Duration
discover-chapters = Chapters
discover-volumes = Volumes
discover-tag-rank = Minimum tag percentage
discover-range = { $from } – { $to }
discover-range-open = { $from }+
discover-minutes = { $value } min
discover-percent = { $value } %
discover-presence = In my lists
discover-presence-any = Any
discover-presence-hide = Hide works in my lists
discover-presence-only = Only in my lists
discover-presence-signed-out = Sign in to filter by your lists.
discover-reset-advanced = Reset advanced
discover-clear-all = Clear all
discover-chip-remove = Remove { $label }
discover-chips-collapsed = { $count ->
    [one] { $count } filter
   *[other] { $count } filters
}
discover-chips-fewer = Fewer
discover-chip-not-applied = Not applied: not available with your account's content settings.
discover-chip-not-read = Not applied: the genres and tags could not be read. Try again later.
discover-chip-format = Format: { $value }
discover-chip-status = Status: { $value }
discover-chip-country = Country: { $value }
discover-chip-source = Source: { $value }
discover-chip-years = Years { $value }
discover-chip-episodes = Episodes { $value }
discover-chip-duration = Duration { $value }
discover-chip-chapters = Chapters { $value }
discover-chip-volumes = Volumes { $value }
discover-chip-tag-rank = Tags at { $value } % or more
discover-chip-hide-listed = Hide works in my lists
discover-chip-only-listed = Only works in my lists
discover-chip-studio = Studio: { $name }
discover-names-not = not
discover-names-legend-in = Include
discover-names-legend-out = Exclude
discover-caption-studio = Works by { $name }
discover-caption-studio-loading = Loading the studio's works…
discover-caption-studio-failed = Not all of the studio's works could be read
discover-studio-retry = Retry
discover-caption-not = not { $name }
discover-caption-episodes = { $value } episodes
discover-caption-duration = { $value } per episode
discover-caption-chapters = { $value } chapters
discover-caption-volumes = { $value } volumes
discover-caption-tag-rank = tags at { $value } % or more
discover-caption-country = from { $value }
discover-caption-adapted = adapted from { $value }
discover-caption-hide-listed = not in my lists
discover-caption-only-listed = in my lists
country-japan = Japan
country-south-korea = South Korea
country-china = China
country-taiwan = Taiwan
season-name-winter = Winter
season-name-spring = Spring
season-name-summer = Summer
season-name-fall = Fall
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
entry-status = Status
entry-score = Score
entry-no-score = No score
entry-score-clear = Clear
entry-score-disliked = Disliked
entry-score-neutral = Neutral
entry-score-liked = Liked
entry-score-stars = { $count ->
    [one] 1 star
   *[other] { $count } stars
}
entry-one-less = One less
entry-one-more = One more
entry-favourite-on = Remove from favourites
entry-favourite-off = Add to favourites
entry-edit = Edit entry
entry-progress-episode = Ep { $count }
entry-progress-chapter = Ch { $count }
entry-out-of = / { $total }
entry-of-total = of { $total }
entry-more-lists = +{ $count }
entry-hidden-pill = Hidden from status lists
entry-private-pill = Private
entry-close = Close
entry-section-progress = Progress
entry-section-dates = Dates
entry-section-notes = Notes
entry-section-lists = Custom lists
entry-section-visibility = Visibility
entry-episodes = Episodes
entry-chapters = Chapters
entry-volumes = Volumes
entry-rewatches = Total rewatches
entry-rereads = Total rereads
entry-start-date = Start date
entry-finish-date = Finish date
entry-today = Today
entry-date-placeholder = YYYY-MM-DD
entry-date-invalid = Not a date: use YYYY-MM-DD.
entry-lists-none = No custom lists of this kind yet.
entry-hide = Hide from status lists
entry-private = Private
entry-delete = Delete entry…
entry-save = Save
entry-delete-title = Remove “{ $title }” from your lists?
entry-delete-body = This deletes the entry on your tracker: its status, progress ({ $progress }), score, dates, rewatches, notes and custom lists.
entry-delete-confirm = Delete entry
entry-deleted = “{ $title }” was removed from your lists.
entry-undo = Undo
entry-blocked-signed-out = Sign in to change your entry.
entry-blocked-unconfirmed = Your account is not confirmed yet: the tracker could not be reached.
entry-blocked-unavailable = Entries cannot be changed from here with this tracker.
entry-blocked-hidden = Your account hides adult works, so this entry cannot be changed here.
entry-blocked-deleting = Removed from your lists. Undo to change it again.
entry-refused-list-gone = A custom list it named is gone from the tracker, so it was undone.
entry-refused-too-late = Too late to undo: the entry was already removed.
entry-refused-invalid = That value does not fit this entry.
entry-refused = The tracker did not accept the change, so it was undone.
entry-failed = The change could not be sent, so it was undone.
entry-score-waiting = The score format is not known yet: it comes with the next sync.
entry-blocked-not-listed = It is no longer in your lists, so nothing was sent.
entry-progress-changed = Progress changed to { $tracker } on the tracker since you opened this.
entry-use-tracker = Use { $count }
entry-keep-mine = Keep { $count }
entry-favourite = Favourite

## Settings → Feeds

feeds-empty = No feeds yet
feeds-add = Add feed
feeds-test = Test
feeds-edit = Edit
feeds-testing = Testing…
feeds-tag-local-http = http · local network
feeds-tag-off = Off
feeds-kind-rss = RSS
feeds-kind-atom = Atom
feeds-kind-torznab = Torznab
feeds-file-unreadable = The feeds file cannot be read. It is left as it is until you fix it by hand.
feeds-file-too-new = The feeds file is from a newer version. It is left as it is.
feeds-file-invalid = { $count ->
    [one] 1 feed in the feeds file has problems. The file is left as it is until you fix it by hand.
   *[other] { $count } feeds in the feeds file have problems. The file is left as it is until you fix it by hand.
}
feeds-add-title = Add feed
feeds-edit-title = Edit feed
feeds-name = Name
feeds-name-placeholder = My feed
feeds-kind = Type
feeds-url = Address
feeds-url-placeholder = https://feeds.example/search?q={"{"}query{"}"}
feeds-url-plain-http = Plain http: anyone on your network can read these requests, key included.
feeds-key = API key
feeds-key-placeholder = Paste the key
feeds-key-saved = Key saved
feeds-key-replace = Replace
feeds-key-remove = Remove
feeds-key-keep = Keep saved key
feeds-key-memory-only = No keyring: the key is kept until { -app-name } closes.
feeds-key-memory-locked = The keyring stayed locked: the key is kept until { -app-name } closes.
feeds-categories = Categories
feeds-media = Media
feeds-enabled = Use in searches
feeds-query-placeholder = Search text
feeds-save = Save
feeds-remove = Remove feed
feeds-remove-confirm = Remove feed and key
feeds-kept = { $count ->
    [one] 1 item
   *[other] { $count } items
}
feeds-dropped = { $count } left out
feeds-skipped = { $count } unreadable
feeds-truncated = Item limit reached
feeds-incomplete = Ended early
feeds-categories-count = { $count ->
    [one] 1 category
   *[other] { $count } categories
}
feeds-mode-search = Search
feeds-mode-book = Book search
feeds-mode-tv = TV search
feeds-mode-movie = Movie search
feeds-mode-music = Music search
feeds-caps-error = Categories not read:
feeds-kind-mismatch = The feed answers as { $kind }, not { $chosen }.
feeds-kind-switch = Use { $kind }
feeds-name-error-empty = The feed needs a name.
feeds-url-error-empty = The feed needs an address.
feeds-url-error-too-long = The address is too long.
feeds-url-error-character = The address has spaces or control characters.
feeds-url-error-scheme = The address must start with https://
feeds-url-error-placeholder-host = Placeholders go in the path or query, not the host.
feeds-url-error-credentials = A user name or password does not go in the address. Put the key in the key field and write {"{"}apikey{"}"}.
feeds-url-error-host = The host or port is not valid.
feeds-url-error-plain-http = Plain http:// works only for this computer or your local network. Use https://
feeds-url-error-placeholder = Unknown placeholder. Use {"{"}query{"}"}, {"{"}season{"}"}, {"{"}episode{"}"}, {"{"}category{"}"} or {"{"}apikey{"}"}.
feeds-url-error-brace = A brace has no pair.
feeds-url-error-key = The address holds a key. Put it in the key field and write {"{"}apikey{"}"} instead.
feeds-url-error-category = {"{"}category{"}"} is for Torznab feeds only.
feeds-url-error-unsupported = This address cannot be used for a feed.
feeds-key-error-invalid = A key is up to 256 characters, with no spaces.
feeds-key-error-corrupt = The stored key is not valid. Replace it.
feeds-key-error-unavailable = The keyring cannot be reached.
feeds-key-error-needed = This address needs an API key.
feeds-error-categories = Too many categories.
feeds-error-too-many = There are too many feeds.
feeds-error-read-only = The feeds file has problems. Fix it by hand first.
feeds-error-not-found = This feed is gone.
feeds-error-failed = Something went wrong. Try again.
feeds-error-changed = The feeds file keeps changing. Try again.
feeds-error-save = The feeds file could not be written.
feeds-error-delete-key = The keyring cannot be reached, so the feed and its key were kept.
feeds-test-error-key = This feed needs its API key.
feeds-test-error-address = The feed's address could not be built.
feeds-test-error-local = The address is on this computer or your local network.
feeds-test-error-not-local = The address is not on this computer or your local network.
feeds-test-error-redirect = The feed redirected somewhere it may not go.
feeds-test-error-refused = The feed refused access (HTTP { $status }). Check its key.
feeds-test-error-rate-limited = The feed asks to slow down. Try again later.
feeds-test-error-status = The feed answered with HTTP { $status }.
feeds-test-error-too-large = The feed's answer is too large.
feeds-test-error-indexer = The indexer answered with an error.
feeds-test-error-not-a-feed = The answer is not a feed.
feeds-test-error-timeout = The feed did not answer in time.
feeds-test-error-unreachable = The feed could not be reached.
feeds-test-error-tls = The feed's secure connection failed.
feeds-test-error-connection = The connection to the feed failed.
feeds-test-error-failed = The feed failed unexpectedly.
feeds-test-error-cancelled = The search was stopped.

## Downloads: why one failed, and why an action did not happen.
download-failed-folder-missing = Its folder was deleted, so it was not downloaded again. Remove it, or add it again to start over.
download-failed-bad-state = What was saved about it could not be read back. Remove it, and add it again to start over.
download-failed-lost = The download engine no longer had it, so it was not downloaded again. Remove it, or add it again to start over.
download-failed-no-space = There was not enough free space on the disk.
download-failed-engine = The download engine stopped it.
download-error-no-space = Not enough free space: it needs { $needed } and { $available } is free, and { $margin } must stay free.
download-error-already-added = This torrent is already in your downloads.
download-error-in-library = This torrent is done and in your library: play it from there.
download-error-not-found = That download is gone.
download-error-feed-gone = The feed this came from was deleted or turned off, so the torrent cannot be fetched.
download-error-not-now = That cannot be done with the download as it is now.
download-error-bad-torrent = The torrent is damaged, or not the one that was asked for.
download-error-invalid-selection = Choose at least one file to download.
download-error-feed = The feed could not give the torrent file.
download-error-store = The library database could not save the download.
download-error-private-mismatch = The download engine read wrongly whether this torrent is private, so it was not started: a private torrent must stay off DHT and peer exchange.
download-error-unsupported = This kind of torrent cannot be downloaded.
download-error-no-peers = There is no one to ask for this torrent: it names no tracker, and finding peers without one (DHT) is off.
download-error-metadata-timeout = The torrent's details did not arrive within a minute. Try again later.
download-error-cancelled = Cancelled.
download-error-folder = The downloads folder could not be used.
download-error-settings = The network settings are not valid.
download-error-engine = The download engine failed. Try again.
download-held-folder-unavailable = The downloads folder is not there, as when its disk is not connected. It goes on once the folder is back.
download-held-no-space = There is not enough free space to add its files to the library: { $margin } must stay free. Free some space; it tries again on the next start, or when you retry.
download-held-not-placed = Its files could not be added to the library yet. It tries again on the next start, or when you retry.
download-held-needs-bsdtar = Some of its files are RAR, 7z or tar archives, which need bsdtar to be added to the library. Install bsdtar, then retry.
download-error-folder-unavailable = The downloads folder is not there, as when its disk is not connected. Connect it and try again.
download-failed-files-missing = Some of its files were deleted or changed, so it was not downloaded again. Remove it, or add it again to start over.

## Find volumes (flow F3)

work-find-volumes = Find volumes
find-title = Find volumes
find-close = Close
find-query-placeholder = Search text
find-titles = Titles
find-search = Search
find-searching = Searching…
find-feed-found = { $count ->
    [one] 1 item
   *[other] { $count } items
}
find-feed-left-out = { $count } filtered
find-feed-left-out-capped = { $count }+ filtered
find-feed-left-query = { $count ->
    [one] 1 without every query word
   *[other] { $count } without every query word
}
find-feed-left-links = { $count ->
    [one] 1 dropped by the link rules
   *[other] { $count } dropped by the link rules
}
find-feed-left-unreadable = { $count ->
    [one] 1 with no title or link
   *[other] { $count } with no title or link
}
find-feed-left-capped = Item cap reached: the rest was not read
find-key-locked = The keyring is locked, so this feed's key could not be read.
find-show-weak = { $count ->
    [one] Show 1 weak match
   *[other] Show { $count } weak matches
}
find-releases = { $count ->
    [one] 1 release
   *[other] { $count } releases
}
find-pick = Download
find-kind-extra = Extras
find-kind-special = Special
find-no-feeds = No feeds yet
find-feeds-off = Every feed is turned off
find-open-feeds = Open feeds
find-nothing = No matching releases
find-volume = Volume { $number }
find-volumes = Volumes { $from }–{ $to }
find-chapter = Chapter { $number }
find-chapters = Chapters { $from }–{ $to }
find-no-number = No volume or chapter
find-new = New
find-partly-new = { $owned } of { $total } on disk
find-owned = On disk
find-age-today = today
find-age-days = { $count ->
    [one] 1 day ago
   *[other] { $count } days ago
}
find-age-months = { $count ->
    [one] 1 month ago
   *[other] { $count } months ago
}
find-age-years = { $count ->
    [one] 1 year ago
   *[other] { $count } years ago
}
find-seeders = { $count ->
    [one] 1 seeder
   *[other] { $count } seeders
}
find-leechers = { $count ->
    [one] 1 leecher
   *[other] { $count } leechers
}
find-lang-english = EN
find-lang-japanese = JP
find-lang-raw = Raw
find-lang-spanish = ES
find-lang-french = FR
find-lang-german = DE
find-lang-italian = IT
find-lang-portuguese = PT
find-lang-chinese = ZH
find-lang-korean = KO

## Find episodes (flows G3 and G4)

work-find-episodes = Find episodes
find-ep-title = Find episodes
find-ep-why-no-release = No release for this episode
find-ep-why-weak-title = Title not a sure match
find-ep-why-not-exact = Episode not a sure match
find-ep-why-not-regular = Not regular episodes
find-ep-why-not-playable = Not playable
find-ep-why-few-seeders = Fewer seeders than you set
find-ep-why-no-language = No release in your subtitle languages
find-ep-episode-placeholder = Episode
find-ep-episode = Episode { $number }
play-untitled = Video
find-ep-episodes = Episodes { $from }–{ $to }
find-ep-season = Season { $season }
find-ep-season-episode = Season { $season } · Episode { $number }
find-ep-season-episodes = Season { $season } · Episodes { $from }–{ $to }
find-ep-no-number = No episode number
find-ep-special = Special
find-ep-ova = OVA
find-ep-movie = Film
find-ep-recap = Recap
find-ep-batch = Batch
find-ep-watched = Watched
find-ep-watching = Watching · { $time }
find-ep-likely = Likely
find-ep-ambiguous = Ambiguous
find-ep-reading = Which episode
find-ep-download = Download
find-ep-play = Play
find-ep-no-feeds = No anime feeds
find-ep-feeds-off = Every anime feed is turned off
find-tag-audio = Audio { $lang }
find-tag-dub = Dub { $lang }
find-tag-sub = Sub { $lang }
find-tag-dual-audio = Dual audio
find-tag-multi-audio = Multi audio
find-tag-multi-subs = Multi subs
find-variant-castellano = Castellano
find-variant-latino = Latino
find-variant-brazilian = BR

download-error-root-in-use = Downloads still use the current folder. Finish or remove them first.

## Settings → Network and downloads

settings-network = Network and downloads
network-tab-general = General
network-tab-connection = Connection
network-no-limit = No limit
network-where = Where files go
network-folder = Manga folder
network-anime-folder = Anime folder
network-folder-error-overlaps-anime = That folder holds the anime folder, or is inside it. Choose another.
network-folder-error-overlaps-manga = That folder holds the manga folder, or is inside it. Choose another.
network-folder-error-overlaps-cache = That folder holds the stream cache, or is inside it. Choose another.
network-folder-change = Change…
network-folder-use = Use
network-folder-picker-accept = Choose
network-folder-error-engine = That folder is inside the download engine's own folder.
network-folder-error-system = That is a system folder. Choose a folder of your own.
network-folder-error-volatile = The system empties that folder on its own. Choose another.
network-folder-error-not-writable = That folder cannot be written to. Choose another, or check its permissions.
network-folder-error-in-use = Downloads still use the current folder. Finish or remove them first.
network-folder-error-failed = The folder could not be changed.
network-seeding = Seeding
network-ratio = Stop at a ratio of
network-hours = Or after
network-unit-hours = hours
network-speed = Speed
network-download = Download limit
network-upload = Upload limit
network-unit-rate = KiB/s
network-connections = Connections
network-listen = Accept incoming connections
network-ports = Ports
network-upnp = Ask the router to open the port (UPnP)
network-peers = Finding peers
network-dht = Find peers without a tracker (DHT)
network-trackers = Ask trackers for peers
network-lan = Allow peers on the local network
network-lan-warning = Devices on your local network can connect to { -app-name }.
network-error-whole = Enter a whole number.
network-error-rate-high = That is more than the highest limit.
network-error-ratio = Enter a number such as 1 or 1.5.
network-error-ratio-high = The ratio can be at most 100.
network-error-hours-high = At most 8760 hours, one year.
network-error-port = Enter a port from 1024 to 65535.
network-error-port-order = The last port must not be below the first.
network-ports-default-in-use = Until then, ports { $from }–{ $to } are used.
network-error-apply = The download engine did not take the new settings.

## Downloads screen

nav-downloads = Downloads
downloads-title = Downloads
downloads-empty = No downloads
downloads-filter-all = All { $count }
downloads-filter-active = Active { $count }
downloads-filter-cache = Cache { $count }
downloads-filter-seeding = Seeding { $count }
downloads-filter-done = Done { $count }
downloads-filter-attention = Needs attention { $count }
downloads-state-metadata = Fetching metadata
downloads-state-queued = Queued
downloads-state-downloading = Downloading
downloads-state-verifying = Checking
downloads-state-placing = Adding to library
downloads-state-seeding = Seeding
downloads-state-done = Done
downloads-state-paused = Paused
downloads-state-failed = Failed
downloads-state-removed = Removed
downloads-state-streaming = Streaming
downloads-state-moving = Moving to library
downloads-cache = Cache
downloads-watched = Watched
downloads-watching = Watching · { $time }
downloads-episode = Episode { $number }
downloads-episodes = Episodes { $start }–{ $end }
downloads-percent = { $percent }%
downloads-of = { $have } of { $total }
downloads-down = ↓ { $rate }
downloads-up = ↑ { $rate }
downloads-peers = { $count ->
    [one] 1 peer
   *[other] { $count } peers
}
downloads-eta-minutes = { $minutes } min left
downloads-eta-hours = { $hours } h left
downloads-ratio = Ratio { $ratio }
downloads-ratio-limit = Ratio { $ratio } of { $limit }
downloads-ratio-private = Ratio { $ratio }, no limit: private torrent
downloads-seeding-time = { $hours } h seeded
downloads-seeding-time-limit = { $hours } h of { $limit } h
downloads-conflict = Its work is linked to another tracker entry, and the link was left as it is.
downloads-conflict-titles = Its work is linked to { $current } on the tracker, not to { $picked }.
downloads-play = Play
downloads-keep = Keep
downloads-pause = Pause
downloads-resume = Resume
downloads-stop-seeding = Stop seeding
downloads-retry = Retry
downloads-open-folder = Open folder
downloads-open-work = Open work
downloads-keep-link = Keep current link
downloads-link-picked = Link to this download's entry
downloads-unlink = Unlink
downloads-remove = Remove
downloads-remove-title = Remove this download?
downloads-remove-library = Also delete the library copy
downloads-remove-facts = What it downloaded so far is deleted.
downloads-remove-facts-keep = The download engine's copy is deleted; the files in the library stay.
downloads-remove-facts-delete = The download engine's copy and the files it added to the library are deleted, except files changed since.
downloads-remove-facts-done-keep = The files in the library stay.
downloads-remove-facts-done-delete = The files it added to the library are deleted, except files changed since.
downloads-cancel = Cancel
downloads-remove-confirm = Remove
downloads-engine-failed = The download engine did not start, so downloads are not moving.
downloads-strays = { $count ->
    [one] A torrent in the downloads folder belongs to no download. It is paused and kept, with its files; nothing was deleted.
   *[other] { $count } torrents in the downloads folder belong to no download. They are paused and kept, with their files; nothing was deleted.
}

## Choosing a torrent's files (flow F3) and the first download (flow F5)

files-title = Choose files
files-close = Close
files-reading = Reading the torrent…
files-cancel = Cancel
files-back = Back
files-all = Select all
files-none = Select none
files-not-readable = Not readable
files-needs-bsdtar = Needs bsdtar
files-selected = { $count ->
    [one] 1 file, { $size }
   *[other] { $count } files, { $size }
}
files-ignored = { $count ->
    [one] 1 part of this link was ignored
   *[other] { $count } parts of this link were ignored
}
files-free = { $size } free
files-download = Download
files-unavailable = Downloads need the library database, which could not be opened.
files-ep-title = Choose an episode
files-ep-selected = { $count ->
    [one] 1 episode · { $size }
   *[other] { $count } episodes · { $size }
}
files-ep-download = { $count ->
    [one] Download 1 episode
   *[other] Download { $count } episodes
}
files-ep-play = Play episode { $number }
files-ep-play-plain = Play
files-ep-chosen = Episode { $number } · { $size }
files-ep-subtitles = Subtitles
files-ep-audio = Audio
files-ep-fonts = Fonts
files-ep-font-files = { $count ->
    [one] 1 file
   *[other] { $count } files
}
files-ep-not-playable = Not playable
files-ep-next = Next
files-ep-creditless-opening = Creditless opening
files-ep-creditless-ending = Creditless ending
files-ep-preview = Preview
notice-download-title = Before your first download
notice-download-ip = The peers and trackers of every torrent can see your IP address. { -app-name } does not hide it.
notice-download-seed-both = Each download is shared until a ratio of { $ratio } or { $hours } hours, whichever comes first.
notice-download-seed-ratio = Each download is shared until a ratio of { $ratio }.
notice-download-seed-time = Each download is shared for { $hours } hours.
notice-download-seed-unlimited = Each download is shared until you stop it.
notice-download-seed-none = Downloads are not shared once they are complete.
notice-download-folder = Files go to { $folder }.
notice-download-network = Network settings
notice-download-continue = Continue

## Now playing bar

now-playing-play = Play
now-playing-pause = Pause
now-playing-next = Next episode
now-playing-stop = Stop
now-playing-small-window = Small window
now-playing-mute = Mute
now-playing-unmute = Unmute
now-playing-volume = Volume
now-playing-fullscreen = Fullscreen
now-playing-leave-fullscreen = Exit fullscreen
mini-player = Mini player
mini-player-expand = Expand
mini-player-close = Close
now-playing-seek = Position
now-playing-audio = Audio
now-playing-subtitles = Subtitles
now-playing-subtitles-off = Off
now-playing-track = Track { $number }
now-playing-cancel = Cancel
now-playing-phase-starting = Starting
now-playing-phase-metadata = Fetching metadata
now-playing-phase-checking = Checking pieces on disk
now-playing-phase-paused = Paused
now-playing-phase-connecting = Connecting to peers
now-playing-phase-buffering = Buffering { $buffered } of { $needed } MiB · { $peers ->
    [one] 1 peer
   *[other] { $peers } peers
}
now-playing-start-over = Start over · { $seconds }
now-playing-keep = Keep
now-playing-episode = Episode { $number }
now-playing-episode-titled = Episode { $number } · { $title }
now-playing-next-no-release = No sure release for Episode { $number }
now-playing-buffering = Buffering
now-playing-play-now = Play now
now-playing-change = Change
now-playing-finding = Finding a release for Episode { $number }
now-playing-finding-any = Finding a release
now-playing-dismiss = Dismiss
now-playing-failed-not-found = This episode is no longer on disk
now-playing-failed-not-playable = This file can't be played
now-playing-failed-player = mpv could not play the episode
now-playing-failed-store = The library could not be read
now-playing-failed-stream = The episode could not be streamed
now-playing-failed-slow = The episode took too long to start
now-playing-failed-no-space = There is not enough free space
now-playing-keep-failed = The episode could not be kept

## Settings → Player

player-mpv = mpv
player-mpv-checking = Checking…
player-mpv-check-again = Check again
player-mpv-not-found = Not found
player-mpv-too-old = { $version } · too old
player-mpv-refused = Can't be used
player-mpv-no-sandbox = No sandbox
player-mpv-change = Change…
player-mpv-choose = Choose…
player-mpv-error-not-found = There is no mpv there.
player-mpv-error-not-a-program = That file is not a program.
player-mpv-error-others-can-change = Other users can change that file or its folder. Choose one only you or the system can change.
player-mpv-error-set-id = That program runs with another user's rights. Choose another.
player-mpv-error-no-version = That program did not say which mpv version it is.
player-mpv-error-too-old = That mpv is { $found }. Version { $needed } or newer is needed.
player-mpv-error-no-sandbox = This system cannot shut mpv off from your files and accounts, so it is not started. It needs Linux 7.1 or newer, or bubblewrap.
player-video = Video
player-video-in-window = In the window
player-video-separate = Separate window
player-hwdec = Hardware decoding
player-own-config = Use my mpv configuration
player-screenshots = Screenshot folder
player-choosing = Choosing releases
player-subtitles = Subtitles
player-quality = Quality
player-quality-2160 = 2160p
player-quality-1080 = 1080p
player-quality-720 = 720p
player-min-seeders = Minimum seeders
player-always-choose = Always let me choose
player-tracks = Tracks
player-audio = Audio
player-show-subtitles = Show subtitles
player-watching = Watching
player-watched-at = Counts as watched at
player-unit-percent = %
player-auto-next = Play the next episode
player-keeps = When I play an episode that isn't downloaded
player-keeps-cache = Keep it in the cache
player-keeps-library = Save it to the library
player-keeps-ask = Ask when it ends
player-add = Add
player-lang-chip = { $position } · { $language }
player-lang-en = EN
player-lang-ja = JP
player-lang-raw = Raw
player-lang-es = ES
player-lang-es-castellano = ES Castellano
player-lang-es-latino = ES Latino
player-lang-pt = PT
player-lang-pt-br = PT-BR
player-lang-fr = FR
player-lang-de = DE
player-lang-it = IT
player-lang-zh = ZH
player-lang-ko = KO
player-error-seeders = Type a whole number from 0 to 9999.
player-error-watched = Type a whole number from 50 to 100.
mpv-needed = mpv is needed to play video
mpv-needed-newer = A newer mpv is needed to play video
mpv-needed-sandbox = Video cannot be played safely on this system
mpv-needed-found = Found { $version }
mpv-needed-needs = Needs { $version }
mpv-needed-close = Close
mpv-needed-settings = Open player settings
now-playing-keep-ask = Keep this episode in your library?
now-playing-keep-no = No
migrate-former-running = { $former } is still running. Close { $former }, then start { -app-name } again.
migrate-failed = { -app-name } could not move your data from { $former }: { $error }. Nothing was deleted. Start { -app-name } again to retry.
migrate-another-start = Another { -app-name } is still moving your data from { $former }. Start { -app-name } again in a moment.
