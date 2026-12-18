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
