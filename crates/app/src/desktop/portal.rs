// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The system's reduce-motion preference, from the XDG desktop portal.
//!
//! The Settings portal defines `org.freedesktop.appearance` /
//! `reduced-motion` (`u`: 0 no preference, 1 reduced; unknown values mean
//! no preference). It is in the interface description shipped with
//! xdg-desktop-portal (`org.freedesktop.portal.Settings.xml`, version 2 of
//! the interface). A portal without the key, or no portal at all, means no
//! preference.

use std::time::Duration;

use zbus::{
    blocking::{Connection, connection},
    zvariant::OwnedValue,
};

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.portal.Settings";
const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "reduced-motion";
/// The portal starts on demand; do not let a slow start hold anything up.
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

/// Reads the preference from the session bus. Blocks for at most a couple
/// of seconds; call it off the UI thread.
#[must_use]
pub fn read_motion_preference() -> MotionPreference {
    match try_read() {
        Ok(value) => MotionPreference::from_portal(value),
        Err(err) => {
            tracing::info!("reduce-motion preference unavailable ({err}); assuming none");
            MotionPreference::NoPreference
        }
    }
}

fn try_read() -> zbus::Result<u32> {
    let conn: Connection = connection::Builder::session()?
        .method_timeout(TIMEOUT)
        .build()?;
    // ReadOne is version 2; Read (deprecated) wraps the value once more.
    let value: OwnedValue = if let Ok(reply) = conn.call_method(
        Some(DESTINATION),
        PATH,
        Some(INTERFACE),
        "ReadOne",
        &(NAMESPACE, KEY),
    ) {
        reply.body().deserialize()?
    } else {
        let reply = conn.call_method(
            Some(DESTINATION),
            PATH,
            Some(INTERFACE),
            "Read",
            &(NAMESPACE, KEY),
        )?;
        let outer: OwnedValue = reply.body().deserialize()?;
        unwrap_variant(outer)?
    };
    let value = unwrap_variant(value)?;
    u32::try_from(value).map_err(Into::into)
}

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

#[cfg(test)]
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
}
