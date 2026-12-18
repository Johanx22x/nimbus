# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# English UI strings. Every id here must exist in every other locale (a test
# checks it). Write { -app-name } for the product name, never the name.

window-title = { -app-name }

## Navigation

nav-back = Back
nav-forward = Forward
nav-library = Library
nav-settings = Settings
nav-account = Account

## Library

library-title = Library
library-hint = Placeholder entries until the library is built.
library-item = Work { $number }

## Work detail

work-title = Work { $number }
work-placeholder = Details of the work will appear here.
work-read = Read

## Reader

reader-title = Work { $number }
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
