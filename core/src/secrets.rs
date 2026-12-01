//! API keys in the system keyring: the Secret Service (GNOME Keyring,
//! KWallet, oo7) natively, or the Secret portal's encrypted file in the
//! Flatpak; Credential Manager on Windows.
//!
//! Every function blocks, possibly on an unlock prompt; call them off the
//! main thread.

use crate::merge::ai::Provider;

/// The Steam Web API key's kind, for reading Workshop required items.
pub const STEAM: &str = "steam";

/// Which provider a key belongs to, as stored in the keyring.
pub fn kind(provider: &Provider) -> &'static str {
    match provider {
        Provider::Anthropic { .. } => "anthropic",
        Provider::OpenAiCompatible { .. } => "openai-compatible",
    }
}

/// The key stored for `kind`, if any.
pub fn get(kind: &str) -> Result<Option<String>, String> {
    store::get(kind)
}

/// Stores `key` for `kind`, replacing any earlier one; an empty key removes
/// it.
pub fn set(kind: &str, key: &str) -> Result<(), String> {
    store::set(kind, key)
}

#[cfg(unix)]
mod store {
    use futures_lite::future::block_on;

    fn label(kind: &str) -> String {
        let name = match kind {
            "anthropic" => "Claude",
            super::STEAM => "Steam Web",
            _ => "OpenAI-compatible",
        };
        format!("DrukhalManager {name} API key")
    }

    fn attributes(kind: &str) -> [(&'static str, &str); 2] {
        [("application", crate::APP_ID), ("provider", kind)]
    }

    fn keyring() -> Result<oo7::Keyring, String> {
        block_on(async {
            let keyring = oo7::Keyring::new().await?;
            keyring.unlock().await?;
            Ok(keyring)
        })
        .map_err(|e: oo7::Error| tf!("No system keyring is available ({error})", error = e))
    }

    pub fn get(kind: &str) -> Result<Option<String>, String> {
        let keyring = keyring()?;
        block_on(async {
            let Some(item) = keyring.search_items(&attributes(kind)).await?.into_iter().next() else {
                return Ok(None);
            };
            let secret = item.secret().await?;
            Ok(Some(String::from_utf8_lossy(secret.as_bytes()).into_owned()))
        })
        .map_err(|e: oo7::Error| tf!("Could not read the API key from the keyring: {error}", error = e))
    }

    pub fn set(kind: &str, key: &str) -> Result<(), String> {
        let keyring = keyring()?;
        block_on(async {
            if key.is_empty() {
                keyring.delete(&attributes(kind)).await
            } else {
                keyring.create_item(&label(kind), &attributes(kind), key, true).await
            }
        })
        .map_err(|e| tf!("Could not save the API key in the keyring: {error}", error = e))
    }
}

/// One generic credential per kind, named for the app and the kind
/// (`io.github.dukko.DrukhalManager/anthropic`).
#[cfg(windows)]
mod store {
    use std::collections::HashMap;
    use std::sync::OnceLock;

    /// Installs the Credential Manager store the first time it's needed.
    fn init() -> Result<(), String> {
        static INIT: OnceLock<Result<(), String>> = OnceLock::new();
        INIT.get_or_init(|| {
            let store = windows_native_keyring_store::Store::new().map_err(|e| tf!("Credential Manager isn't available ({error})", error = e))?;
            keyring_core::set_default_store(store);
            Ok(())
        })
        .clone()
    }

    /// The credential is addressed by its target name, as in keyring 3, so
    /// keys saved by earlier versions are still found.
    fn entry(kind: &str) -> Result<keyring_core::Entry, String> {
        init()?;
        let target = format!("{}/{kind}", crate::APP_ID);
        let modifiers = HashMap::from([("target", target.as_str())]);
        keyring_core::Entry::new_with_modifiers(crate::APP_ID, kind, &modifiers).map_err(|e| tf!("Credential Manager isn't available ({error})", error = e))
    }

    pub fn get(kind: &str) -> Result<Option<String>, String> {
        match entry(kind)?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(tf!("Could not read the API key from Credential Manager: {error}", error = e)),
        }
    }

    pub fn set(kind: &str, key: &str) -> Result<(), String> {
        let entry = entry(kind)?;
        let result = if key.is_empty() {
            match entry.delete_credential() {
                Err(keyring_core::Error::NoEntry) => Ok(()),
                other => other,
            }
        } else {
            entry.set_password(key)
        };
        result.map_err(|e| tf!("Could not save the API key in Credential Manager: {error}", error = e))
    }
}

#[cfg(test)]
mod tests {
    /// Uses the real keyring, under a throwaway provider name. Run with
    /// `cargo test -- --ignored keyring`.
    #[test]
    #[ignore]
    fn keyring_round_trip() {
        let kind = "drukhal-selftest";
        super::set(kind, "first").unwrap();
        super::set(kind, "second").unwrap();
        assert_eq!(super::get(kind).unwrap().as_deref(), Some("second"), "replaced, not duplicated");
        super::set(kind, "").unwrap();
        assert_eq!(super::get(kind).unwrap(), None);
    }
}
