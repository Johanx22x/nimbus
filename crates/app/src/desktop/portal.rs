// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The system's reduce-motion preference.
//!
//! Sources, all checked on this machine (xdg-desktop-portal 1.22) before
//! being relied on; motion is reduced if any of them asks for it:
//!
//! 1. The Settings portal's `org.freedesktop.appearance` / `reduced-motion`
//!    (`u`: 0 no preference, 1 reduced; unknown values mean no preference),
//!    defined in `org.freedesktop.portal.Settings.xml`, interface version 2.
//! 2. The same portal's `org.gnome.desktop.interface` / `enable-animations`
//!    (`b`), the `GSettings` key behind GTK's `gtk-enable-animations`, which
//!    the GTK and GNOME portal backends expose.
//! 3. `gtk-enable-animations` in `$XDG_CONFIG_HOME/gtk-4.0/settings.ini`
//!    or `gtk-3.0/settings.ini`, for desktops without either key.
//!
//! None of them answering means no preference: animation stays on.
//!
//! On Windows there is no portal yet: no preference.

#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use zbus::{
    blocking::{Connection, connection},
    zvariant::OwnedValue,
};

#[cfg(unix)]
const DESTINATION: &str = "org.freedesktop.portal.Desktop";
#[cfg(unix)]
const PATH: &str = "/org/freedesktop/portal/desktop";
#[cfg(unix)]
const INTERFACE: &str = "org.freedesktop.portal.Settings";
#[cfg(unix)]
const APPEARANCE: (&str, &str) = ("org.freedesktop.appearance", "reduced-motion");
#[cfg(unix)]
const GNOME: (&str, &str) = ("org.gnome.desktop.interface", "enable-animations");
/// The portal starts on demand; do not let a slow start hold anything up.
#[cfg(unix)]
const TIMEOUT: Duration = Duration::from_secs(2);

/// The system's motion preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MotionPreference {
    /// No preference, or the portal does not say.
    #[default]
    NoPreference,
    /// The user asked for less motion.
    Reduced,
}

impl MotionPreference {
    /// Maps the portal's value; unknown values mean no preference.
    #[must_use]
    pub fn from_portal(value: u32) -> Self {
        if value == 1 {
            Self::Reduced
        } else {
            Self::NoPreference
        }
    }
}

/// Reads the preference. Blocks for at most a few seconds; call it off the
/// UI thread.
#[cfg(unix)]
#[must_use]
pub fn read_motion_preference() -> MotionPreference {
    let mut answers = Vec::new();
    match connection::Builder::session().and_then(|b| b.method_timeout(TIMEOUT).build()) {
        Ok(conn) => {
            if let Ok(value) = read(&conn, APPEARANCE).and_then(|v| Ok(u32::try_from(v)?)) {
                answers.push(MotionPreference::from_portal(value));
            }
            if let Ok(value) = read(&conn, GNOME).and_then(|v| Ok(bool::try_from(v)?)) {
                answers.push(from_enable_animations(value));
            }
        }
        Err(err) => tracing::info!("no session bus for the motion preference: {err}"),
    }
    if answers.is_empty() {
        answers.extend(gtk_settings_ini());
    }
    let preference = combine(&answers);
    tracing::info!(?answers, ?preference, "motion preference");
    preference
}

/// No portal on Windows yet: no preference, so animation stays on.
/// Reads the preference: "Animation effects" off in Windows's settings
/// asks for less motion.
#[cfg(windows)]
#[must_use]
pub fn read_motion_preference() -> MotionPreference {
    match winsys::animations_on() {
        Ok(on) => from_enable_animations(on),
        Err(err) => {
            tracing::info!("cannot read the animation setting: {err}");
            MotionPreference::NoPreference
        }
    }
}

/// Elsewhere there is no source: no preference.
#[cfg(not(any(unix, windows)))]
#[must_use]
pub fn read_motion_preference() -> MotionPreference {
    MotionPreference::NoPreference
}

/// Reduced if any source asks for it.
#[cfg(unix)]
fn combine(answers: &[MotionPreference]) -> MotionPreference {
    if answers.contains(&MotionPreference::Reduced) {
        MotionPreference::Reduced
    } else {
        MotionPreference::NoPreference
    }
}

#[cfg(any(unix, windows))]
fn from_enable_animations(enabled: bool) -> MotionPreference {
    if enabled {
        MotionPreference::NoPreference
    } else {
        MotionPreference::Reduced
    }
}

#[cfg(unix)]
fn read(conn: &Connection, (namespace, key): (&str, &str)) -> zbus::Result<OwnedValue> {
    // ReadOne is version 2; Read (deprecated) wraps the value once more.
    let value: OwnedValue = if let Ok(reply) = conn.call_method(
        Some(DESTINATION),
        PATH,
        Some(INTERFACE),
        "ReadOne",
        &(namespace, key),
    ) {
        reply.body().deserialize()?
    } else {
        let reply = conn.call_method(
            Some(DESTINATION),
            PATH,
            Some(INTERFACE),
            "Read",
            &(namespace, key),
        )?;
        reply.body().deserialize()?
    };
    unwrap_variant(value)
}

#[cfg(unix)]
fn gtk_settings_ini() -> Option<MotionPreference> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".config")))?;
    ["gtk-4.0", "gtk-3.0"].iter().find_map(|dir| {
        let text = std::fs::read_to_string(config.join(dir).join("settings.ini")).ok()?;
        parse_gtk_ini(&text).map(from_enable_animations)
    })
}

#[cfg(unix)]
/// `gtk-enable-animations` from a GTK `settings.ini`, if set.
fn parse_gtk_ini(text: &str) -> Option<bool> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        if key.trim() != "gtk-enable-animations" {
            return None;
        }
        match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" => Some(true),
            "0" | "false" | "no" => Some(false),
            _ => None,
        }
    })
}

#[cfg(unix)]
/// Peels nested variants off a value.
fn unwrap_variant(value: OwnedValue) -> zbus::Result<OwnedValue> {
    let mut value = value;
    loop {
        let inner = match &*value {
            zbus::zvariant::Value::Value(inner) => OwnedValue::try_from(&**inner)?,
            _ => return Ok(value),
        };
        value = inner;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn portal_values_map_as_specified() {
        assert_eq!(
            MotionPreference::from_portal(0),
            MotionPreference::NoPreference
        );
        assert_eq!(MotionPreference::from_portal(1), MotionPreference::Reduced);
        assert_eq!(
            MotionPreference::from_portal(7),
            MotionPreference::NoPreference
        );
    }

    #[test]
    fn any_source_asking_for_less_motion_wins() {
        use MotionPreference::{NoPreference, Reduced};
        assert_eq!(combine(&[]), NoPreference);
        assert_eq!(combine(&[NoPreference, NoPreference]), NoPreference);
        assert_eq!(combine(&[NoPreference, Reduced]), Reduced);
        assert_eq!(from_enable_animations(false), Reduced);
    }

    #[test]
    fn gtk_settings_ini_is_parsed() {
        let ini = "[Settings]\ngtk-theme-name=X\ngtk-enable-animations = 0\n";
        assert_eq!(parse_gtk_ini(ini), Some(false));
        assert_eq!(parse_gtk_ini("gtk-enable-animations=true"), Some(true));
        assert_eq!(parse_gtk_ini("[Settings]\ngtk-theme-name=X\n"), None);
    }
}
