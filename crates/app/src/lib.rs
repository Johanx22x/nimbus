// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The desktop application: the GPUI shell, its screens and the desktop
//! integration. The binary in `main.rs` only calls [`shell::run`].
//!
//! Where other crates plug in:
//! - **storage**: the library screen ([`ui::library`]) lists placeholder
//!   entries until it reads works from the database; [`nav::WorkKey`]
//!   stands in for its identifier.
//! - **reader**: hands page bytes to [`images::ImageCache`] with
//!   [`images::ImageInput::Bytes`]; the reader screen ([`ui::reader`])
//!   then draws them.
//! - **tracker**: [`account::Account`] takes login redirects from
//!   [`links::LinkInbox`] and checks them with the tracker crate's login
//!   functions.
//! - **design**: the approved tokens replace the placeholders in
//!   [`theme::Theme`].

pub mod account;
pub mod desktop;
pub mod i18n;
pub mod images;
pub mod licences;
pub mod links;
pub mod nav;
pub mod prefs;
pub mod reader_view;
pub mod scroll;
pub mod services;
pub mod settings;
pub mod shell;
pub mod theme;
pub mod ui;
