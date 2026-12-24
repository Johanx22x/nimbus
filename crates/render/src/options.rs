// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! mpv options for the library, from the command-line flags M3 passes
//! the mpv program (`player::process::flags`).
//!
//! S5f found that libmpv takes the whole flag set through
//! `mpv_set_option_string(name, value)` with two exceptions, handled
//! here so the helper can reuse `flags::args` unchanged:
//!
//! - `--scripts-clr` (and any `--NAME-clr`) is a command-line form only.
//!   Setting `scripts` to `""` is not the same (it reads back as a list
//!   with one empty item); the library form is an empty
//!   `MPV_FORMAT_NODE_ARRAY`, [`OptionValue::EmptyList`].
//! - `own_config` means something else in a library: libmpv loads no
//!   configuration by default, so with the program's "own configuration"
//!   plan it would still load none. [`ConfigPolicy`] always sets `config`
//!   explicitly, and with [`ConfigPolicy::Own`] also `config-dir`.
//!
//! And the helper's output is always `vo=libmpv`, the render API's own
//! video output; any `vo` in the flags is replaced.
//!
//! Rejected: a typed option list of our own. It would be a second copy of
//! `flags.rs` that can drift from what M3 reads back; S5f compiled
//! `flags.rs` unchanged for the same reason.

use thiserror::Error;

/// What an option is set to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OptionValue {
    /// Through `mpv_set_option_string`.
    Text(String),
    /// An empty list, through `mpv_set_option` with an empty node array.
    EmptyList,
}

/// One option for `mpv_set_option*`: a name without the leading `--`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MpvOption {
    name: String,
    value: OptionValue,
}

/// A flag or option that cannot be given to libmpv.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum OptionError {
    /// Not of the form `--name=value` or `--name-clr`.
    #[error("not an mpv option flag")]
    NotAFlag,
    /// `--name` with no value: the M3 flags never use it, and a bare name
    /// means different things for different options.
    #[error("option {0:?} has no value")]
    NoValue(String),
    /// The name holds something other than ASCII letters, digits, `-`
    /// and `_`, or is empty.
    #[error("bad option name {0:?}")]
    BadName(String),
    /// A NUL byte, which a C string cannot hold.
    #[error("option {0:?} holds a NUL byte")]
    Nul(String),
}

fn check_name(name: &str) -> Result<(), OptionError> {
    let ok = !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(OptionError::BadName(name.to_owned()))
    }
}

impl MpvOption {
    /// `name=value`.
    ///
    /// # Errors
    /// A bad name, or a NUL byte in the value.
    pub fn text(name: &str, value: &str) -> Result<Self, OptionError> {
        check_name(name)?;
        if value.contains('\0') {
            return Err(OptionError::Nul(name.to_owned()));
        }
        Ok(Self {
            name: name.to_owned(),
            value: OptionValue::Text(value.to_owned()),
        })
    }

    /// `name` set to an empty list.
    ///
    /// # Errors
    /// A bad name.
    pub fn empty_list(name: &str) -> Result<Self, OptionError> {
        check_name(name)?;
        Ok(Self {
            name: name.to_owned(),
            value: OptionValue::EmptyList,
        })
    }

    /// One command-line flag: `--name=value` (split at the first `=`) or
    /// `--name-clr`.
    ///
    /// # Errors
    /// See [`OptionError`].
    pub fn from_flag(flag: &str) -> Result<Self, OptionError> {
        let body = flag.strip_prefix("--").ok_or(OptionError::NotAFlag)?;
        match body.split_once('=') {
            Some((name, value)) => Self::text(name, value),
            None => match body.strip_suffix("-clr") {
                Some(list) => Self::empty_list(list),
                None => Err(OptionError::NoValue(body.to_owned())),
            },
        }
    }

    /// The name, without `--`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The value.
    #[must_use]
    pub fn value(&self) -> &OptionValue {
        &self.value
    }
}

/// Whether mpv reads a configuration folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigPolicy {
    /// `config=no`: no configuration file at all (Nimbus's default).
    Isolated,
    /// `config=yes` with this `config-dir`: the user's own mpv
    /// configuration. The sandbox must then let the helper read it.
    Own {
        /// The folder mpv reads `mpv.conf` and the rest from.
        dir: String,
    },
}

/// Options in the order they are set, one value per name: setting a name
/// again replaces its value where it stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OptionSet {
    options: Vec<MpvOption>,
}

impl OptionSet {
    /// No options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets one option; a repeated name keeps its first position and the
    /// last value. (Options are all set before `mpv_initialize`, which is
    /// when mpv reads them, so their order does not change the result.)
    pub fn set(&mut self, option: MpvOption) {
        match self.options.iter_mut().find(|o| o.name == option.name) {
            Some(old) => old.value = option.value,
            None => self.options.push(option),
        }
    }

    /// The options in order.
    #[must_use]
    pub fn options(&self) -> &[MpvOption] {
        &self.options
    }

    /// The value set for `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&OptionValue> {
        self.options
            .iter()
            .find(|o| o.name == name)
            .map(|o| &o.value)
    }

    /// The helper's options: M3's flags (`flags::args`), then the
    /// configuration policy, then `vo=libmpv`.
    ///
    /// # Errors
    /// The first flag libmpv cannot take.
    pub fn for_helper<'a>(
        flags: impl IntoIterator<Item = &'a str>,
        config: &ConfigPolicy,
    ) -> Result<Self, OptionError> {
        let mut set = Self::new();
        for flag in flags {
            set.set(MpvOption::from_flag(flag)?);
        }
        match config {
            ConfigPolicy::Isolated => set.set(MpvOption::text("config", "no")?),
            ConfigPolicy::Own { dir } => {
                set.set(MpvOption::text("config", "yes")?);
                set.set(MpvOption::text("config-dir", dir)?);
            }
        }
        set.set(MpvOption::text("vo", "libmpv")?);
        Ok(set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn text(v: &str) -> OptionValue {
        OptionValue::Text(v.to_owned())
    }

    #[test]
    fn a_flag_splits_at_the_first_equals_sign() {
        let o = MpvOption::from_flag("--demuxer-lavf-o=format_whitelist=[mov,matroska]").unwrap();
        assert_eq!(o.name(), "demuxer-lavf-o");
        assert_eq!(o.value(), &text("format_whitelist=[mov,matroska]"));
        // An empty value is a value (`--stream-record=`).
        let o = MpvOption::from_flag("--stream-record=").unwrap();
        assert_eq!(o.value(), &text(""));
    }

    #[test]
    fn clr_flags_become_empty_lists() {
        let o = MpvOption::from_flag("--scripts-clr").unwrap();
        assert_eq!(o.name(), "scripts");
        assert_eq!(o.value(), &OptionValue::EmptyList);
    }

    #[test]
    fn malformed_flags_are_refused() {
        assert_eq!(
            MpvOption::from_flag("scripts=a"),
            Err(OptionError::NotAFlag)
        );
        assert_eq!(MpvOption::from_flag("-x=1"), Err(OptionError::NotAFlag));
        assert_eq!(
            MpvOption::from_flag("--fs"),
            Err(OptionError::NoValue("fs".into()))
        );
        assert_eq!(
            MpvOption::from_flag("--=1"),
            Err(OptionError::BadName(String::new()))
        );
        assert_eq!(
            MpvOption::from_flag("---x=1"),
            Err(OptionError::BadName("-x".into()))
        );
        assert_eq!(
            MpvOption::from_flag("--a b=1"),
            Err(OptionError::BadName("a b".into()))
        );
        assert_eq!(
            MpvOption::from_flag("--clr"),
            Err(OptionError::NoValue("clr".into()))
        );
        assert_eq!(
            MpvOption::from_flag("---clr"),
            Err(OptionError::BadName(String::new()))
        );
        assert_eq!(
            MpvOption::from_flag("--title=a\0b"),
            Err(OptionError::Nul("title".into()))
        );
        assert!(MpvOption::text("vd_lavc-1", "x").is_ok());
    }

    #[test]
    fn a_name_set_again_keeps_its_place_and_takes_the_new_value() {
        let mut s = OptionSet::new();
        s.set(MpvOption::text("a", "1").unwrap());
        s.set(MpvOption::text("b", "2").unwrap());
        s.set(MpvOption::empty_list("a").unwrap());
        let names: Vec<&str> = s.options().iter().map(MpvOption::name).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(s.get("a"), Some(&OptionValue::EmptyList));
        assert_eq!(s.get("c"), None);
    }

    #[test]
    fn the_helper_isolates_configuration_and_renders_through_libmpv() {
        let flags = [
            "--config=no",
            "--config-dir=/run/x/config",
            "--scripts-clr",
            "--vo=null",
        ];
        let s = OptionSet::for_helper(flags, &ConfigPolicy::Isolated).unwrap();
        assert_eq!(s.get("config"), Some(&text("no")));
        assert_eq!(s.get("config-dir"), Some(&text("/run/x/config")));
        assert_eq!(s.get("scripts"), Some(&OptionValue::EmptyList));
        assert_eq!(s.get("vo"), Some(&text("libmpv")));
    }

    #[test]
    fn an_own_configuration_turns_config_on_explicitly() {
        // flags.rs with own_config=true sets neither config nor config-dir.
        let s = OptionSet::for_helper(
            ["--idle=yes"],
            &ConfigPolicy::Own {
                dir: "/home/u/.config/mpv".into(),
            },
        )
        .unwrap();
        assert_eq!(s.get("config"), Some(&text("yes")));
        assert_eq!(s.get("config-dir"), Some(&text("/home/u/.config/mpv")));
        assert_eq!(s.options().len(), 4);
        // Even when the flags said otherwise.
        let s = OptionSet::for_helper(["--config=no"], &ConfigPolicy::Own { dir: "/d".into() })
            .unwrap();
        assert_eq!(s.get("config"), Some(&text("yes")));
    }

    #[test]
    fn the_first_bad_flag_fails_the_whole_set() {
        let got = OptionSet::for_helper(["--ok=1", "--bare"], &ConfigPolicy::Isolated);
        assert_eq!(got, Err(OptionError::NoValue("bare".into())));
    }

    proptest! {
        /// Every `--name=value` with a good name and no NUL round-trips.
        #[test]
        fn good_flags_round_trip(name in "[a-z][a-z0-9-]{0,20}", value in "[^\0]{0,40}") {
            let o = MpvOption::from_flag(&format!("--{name}={value}")).unwrap();
            prop_assert_eq!(o.name(), name.as_str());
            prop_assert_eq!(o.value(), &OptionValue::Text(value));
        }
    }
}
