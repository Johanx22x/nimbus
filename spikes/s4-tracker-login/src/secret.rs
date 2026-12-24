// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Token storage in the OS secret store (freedesktop Secret Service).
//!
//! Tracker-agnostic: an entry is `(service, account)`, where the service is
//! the app id and the account names the tracker adapter. There is no
//! fallback to a file: when no secret service answers, or the user does not
//! unlock the collection, the caller keeps the token in memory for this
//! session only and says so (docs/spikes/s4.md, finding on storage).

use std::{fmt, sync::Arc};

use keyring_core::{Entry, Error};
use zeroize::Zeroizing;

use crate::token::AccessToken;

/// What went wrong, in terms the UI can act on.
#[derive(Debug)]
pub enum StoreError {
    /// No secret service on the bus, or the collection stayed locked
    /// (the user dismissed the unlock prompt).
    Unavailable(String),
    /// Something stored there is not a token we wrote.
    Corrupt,
    Other(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(why) => write!(f, "secret store unavailable: {why}"),
            Self::Corrupt => f.write_str("the stored token is not valid"),
            Self::Other(why) => write!(f, "secret store error: {why}"),
        }
    }
}

impl std::error::Error for StoreError {}

fn classify(e: Error) -> StoreError {
    match e {
        Error::NoStorageAccess(inner) => StoreError::Unavailable(inner.to_string()),
        // Measured: with no secret service on the bus, keyring-core reports
        // a platform failure carrying D-Bus `ServiceUnknown`, not
        // `NoStorageAccess`. Platform errors come from D-Bus and carry no
        // secret bytes, so their text is safe to show.
        Error::PlatformFailure(inner) => {
            let text = inner.to_string();
            if text.contains("ServiceUnknown") || text.contains("org.freedesktop.secrets") {
                StoreError::Unavailable("no secret service is running".into())
            } else {
                StoreError::Other(text)
            }
        }
        Error::BadEncoding(_) | Error::BadDataFormat(..) => StoreError::Corrupt,
        // Never include the error's payload: some variants carry bytes.
        other => StoreError::Other(variant_name(&other)),
    }
}

fn variant_name(e: &Error) -> String {
    let dbg = format!("{e:?}");
    dbg.split(['(', ' ', '{'])
        .next()
        .unwrap_or("unknown")
        .to_owned()
}

/// Connects to the session bus's secret service and makes it the default
/// store. Fails when there is no secret service at all.
pub fn init() -> Result<(), StoreError> {
    let store = zbus_secret_service_keyring_store::Store::new().map_err(classify)?;
    keyring_core::set_default_store(store as Arc<_>);
    Ok(())
}

/// One stored token: `(service, account)` in the default collection.
pub struct TokenSlot {
    entry: Entry,
}

impl TokenSlot {
    pub fn new(service: &str, account: &str) -> Result<Self, StoreError> {
        let label = format!("{service} access token ({account})");
        let modifiers = std::collections::HashMap::from([("label", label.as_str())]);
        Entry::new_with_modifiers(service, account, &modifiers)
            .map(|entry| Self { entry })
            .map_err(classify)
    }

    /// Stores the token, replacing any earlier one. May show the unlock
    /// prompt if the collection is locked.
    pub fn save(&self, token: &AccessToken) -> Result<(), StoreError> {
        self.entry.set_password(token.expose()).map_err(classify)
    }

    /// The stored token, `None` if there is none.
    pub fn load(&self) -> Result<Option<AccessToken>, StoreError> {
        match self.entry.get_password() {
            Ok(raw) => {
                let raw = Zeroizing::new(raw);
                AccessToken::parse(&raw)
                    .map(Some)
                    .map_err(|_| StoreError::Corrupt)
            }
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(classify(e)),
        }
    }

    /// Removes the token; succeeds if there was none.
    pub fn delete(&self) -> Result<(), StoreError> {
        match self.entry.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(classify(e)),
        }
    }
}

/// The same save, load and delete through oo7, for comparison with the
/// keyring-core store. Returns whether the secret read back matched.
pub fn oo7_check(service: &str, account: &str, secret: &AccessToken) -> Result<bool, String> {
    futures_lite::future::block_on(async {
        let keyring = oo7::Keyring::new().await.map_err(|e| e.to_string())?;
        // Shows the unlock prompt if the collection is locked.
        keyring.unlock().await.map_err(|e| e.to_string())?;
        let attrs = vec![("service", service), ("username", account)];
        let label = format!("{service} access token ({account})");
        keyring
            .create_item(&label, &attrs, secret.expose().as_bytes(), true)
            .await
            .map_err(|e| e.to_string())?;
        let items = keyring
            .search_items(&attrs)
            .await
            .map_err(|e| e.to_string())?;
        let mut same = false;
        for item in items {
            let back = item.secret().await.map_err(|e| e.to_string())?;
            same |= &*back == secret.expose().as_bytes();
        }
        keyring.delete(&attrs).await.map_err(|e| e.to_string())?;
        Ok(same)
    })
}
