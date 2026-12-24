// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Windows Credential Manager as the item store (ADR 0006), through
//! the `keyring` project's Windows store.
//!
//! An item is one generic credential, persisted on this machine only
//! (it does not roam). Credentials have no attributes to search by, so
//! the item's attributes are its target name: [`TARGET_PREFIX`], then
//! the attributes sorted and form-encoded. The label is the credential's
//! comment, which the Credential Manager shows. The secret is stored as
//! its bytes, never widened to UTF-16, so a 2560-byte blob holds tokens
//! of up to that length.
//!
//! Credential Manager has no per-app access control: any program of this
//! user can read these items, as with the Secret Service on Linux.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use keyring_core::{Entry, Error, api::CredentialStore};
use zeroize::Zeroizing;

use super::{Backend, Found, ItemKey, Unavailable};
use crate::error::clean;

/// What every item's target name starts with: the app's items only.
pub(super) fn target_prefix() -> String {
    format!("{}:", domain::product::BINARY)
}

/// The item store on the Credential Manager.
pub(super) struct Credentials {
    store: Arc<CredentialStore>,
}

impl Credentials {
    pub(super) fn connect() -> Result<Box<dyn Backend>, Unavailable> {
        let store: Arc<CredentialStore> =
            windows_native_keyring_store::Store::new().map_err(classify)?;
        Ok(Box::new(Self { store }))
    }

    /// The entry for the target name `target`.
    fn entry(&self, target: &str) -> Result<Entry, Unavailable> {
        let modifiers = HashMap::from([("target", target), ("persistence", "Local")]);
        // Service and user are not used once a target is given.
        self.store.build("", "", Some(&modifiers)).map_err(classify)
    }

    /// Every item of the app, by target name, whose attributes include
    /// all of `attributes`.
    fn matching(&self, attributes: &[(&str, &str)]) -> Result<Vec<(String, Entry)>, Unavailable> {
        let pattern = format!("^{}", regex_escape(&target_prefix()));
        let spec = HashMap::from([("pattern", pattern.as_str())]);
        let want: BTreeMap<&str, &str> = attributes.iter().copied().collect();
        let mut found = Vec::new();
        for entry in self.store.search(&spec).map_err(classify)? {
            let Ok(info) = entry.get_attributes() else {
                // Gone since the search.
                continue;
            };
            let Some(target) = info.get("target_name") else {
                continue;
            };
            let Some(have) = attributes_of(target) else {
                continue;
            };
            if want
                .iter()
                .all(|(k, v)| have.get(*k).map(String::as_str) == Some(*v))
            {
                found.push((target.clone(), entry));
            }
        }
        Ok(found)
    }

    fn write(&self, key: &ItemKey, secret: &[u8]) -> Result<(), Unavailable> {
        let entry = self.entry(&target_name(key))?;
        entry.set_secret(secret).map_err(classify)?;
        entry
            .update_attributes(&HashMap::from([("comment", key.label())]))
            .map_err(classify)
    }
}

impl Backend for Credentials {
    fn save(&self, key: &ItemKey, secret: &str) -> Result<(), Unavailable> {
        self.write(key, secret.as_bytes())
    }

    fn load(&self, key: &ItemKey) -> Result<Option<Zeroizing<Vec<u8>>>, Unavailable> {
        match self.entry(&target_name(key))?.get_secret() {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(classify(e)),
        }
    }

    fn delete(&self, key: &ItemKey) -> Result<(), Unavailable> {
        for (_, entry) in self.matching(&key.attrs())? {
            gone(entry.delete_credential())?;
        }
        Ok(())
    }

    fn delete_exact(&self, key: &ItemKey) -> Result<(), Unavailable> {
        gone(self.entry(&target_name(key))?.delete_credential())
    }

    fn find(&self, attributes: &[(&str, &str)]) -> Result<Vec<Found>, Unavailable> {
        let mut out = Vec::new();
        for (target, entry) in self.matching(attributes)? {
            let secret = match entry.get_secret() {
                Ok(secret) => Zeroizing::new(secret),
                Err(Error::NoEntry) => continue,
                Err(e) => return Err(classify(e)),
            };
            let label = entry
                .get_attributes()
                .ok()
                .and_then(|a| a.get("comment").cloned())
                .unwrap_or_default();
            let attributes = attributes_of(&target)
                .unwrap_or_default()
                .into_iter()
                .collect();
            out.push(Found {
                key: ItemKey::found(label, attributes),
                secret,
            });
        }
        Ok(out)
    }

    fn save_raw(&self, key: &ItemKey, secret: &[u8]) -> Result<(), Unavailable> {
        self.write(key, secret)
    }
}

/// A delete that found nothing to delete succeeded.
fn gone(result: keyring_core::Result<()>) -> Result<(), Unavailable> {
    match result {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(e) => Err(classify(e)),
    }
}

/// The target name of `key`: the prefix, then its attributes sorted by
/// name and form-encoded, so the same attributes always name the same
/// credential.
pub(super) fn target_name(key: &ItemKey) -> String {
    let sorted: BTreeMap<&str, &str> = key.attrs().into_iter().collect();
    let mut encoded = form_urlencoded::Serializer::new(String::new());
    for (k, v) in sorted {
        encoded.append_pair(k, v);
    }
    format!("{}{}", target_prefix(), encoded.finish())
}

/// The attributes a target name of ours holds; `None` for one of
/// another program's.
pub(super) fn attributes_of(target: &str) -> Option<BTreeMap<String, String>> {
    let rest = target.strip_prefix(&target_prefix())?;
    Some(
        form_urlencoded::parse(rest.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect(),
    )
}

/// `text` with the characters a regular expression gives meaning to
/// escaped.
fn regex_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if r"\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Maps the store's errors to what the UI can act on. They carry no
/// secret bytes but `BadEncoding`, which is never shown.
fn classify(e: Error) -> Unavailable {
    match e {
        Error::NoStorageAccess(_) => Unavailable::NoService,
        Error::BadEncoding(_) | Error::BadDataFormat(..) => {
            Unavailable::Failed("an item of the store is not readable".to_owned())
        }
        other => Unavailable::Failed(clean(&other.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(app: &str) -> ItemKey {
        ItemKey::new(
            "Example tracker session (example)".to_owned(),
            vec![
                ("tracker", "example".to_owned()),
                ("application", app.to_owned()),
            ],
        )
    }

    #[test]
    fn the_target_name_is_the_sorted_attributes() {
        let target = target_name(&key("io.example.App"));
        assert_eq!(
            target,
            format!(
                "{}application=io.example.App&tracker=example",
                target_prefix()
            )
        );
        let back = attributes_of(&target).unwrap();
        assert_eq!(
            back.get("application").map(String::as_str),
            Some("io.example.App")
        );
        assert_eq!(back.get("tracker").map(String::as_str), Some("example"));
        assert_eq!(attributes_of("other-program:x=y"), None);
        // Values that would break the name are encoded.
        let odd = ItemKey::new("x".into(), vec![("application", "a&b=c".into())]);
        let back = attributes_of(&target_name(&odd)).unwrap();
        assert_eq!(back.get("application").map(String::as_str), Some("a&b=c"));
    }

    /// The real Credential Manager, on CI's Windows runner: an app id of
    /// the test's own, removed at the end.
    #[test]
    fn credential_manager_round_trip() {
        let app = format!("io.example.Test{}", std::process::id());
        let store = Credentials::connect().unwrap();
        let item = key(&app);
        assert_eq!(store.load(&item).unwrap(), None);
        store.save(&item, "token-1").unwrap();
        assert_eq!(
            store.load(&item).unwrap().as_deref().map(Vec::as_slice),
            Some(&b"token-1"[..])
        );
        // Saving again replaces it.
        store.save(&item, "token-2").unwrap();
        let found = store.find(&[("application", app.as_str())]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].secret.as_slice(), b"token-2");
        assert_eq!(found[0].key.label(), item.label());
        assert_eq!(found[0].key.attrs().len(), 2);
        // Bytes as stored, not UTF-16.
        store.save_raw(&item, &[0xff, 0x00, 0x01]).unwrap();
        assert_eq!(
            store.load(&item).unwrap().as_deref().map(Vec::as_slice),
            Some(&[0xff, 0x00, 0x01][..])
        );
        store.delete(&item).unwrap();
        assert_eq!(store.load(&item).unwrap(), None);
        assert!(
            store
                .find(&[("application", app.as_str())])
                .unwrap()
                .is_empty()
        );
        // Deleting what is gone succeeds.
        store.delete(&item).unwrap();
        store.delete_exact(&item).unwrap();
    }
}
