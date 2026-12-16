//! API keys in the system keyring: the Secret Service (GNOME Keyring,
//! KWallet, oo7) natively, or the Secret portal's encrypted file in the
//! Flatpak; Credential Manager on Windows.
//!
//! Every function blocks, possibly on an unlock prompt; call them off the
//! main thread.

use crate::merge::ai::Provider;

/// The Steam Web API key's kind, for reading Workshop required items.
pub const STEAM: &str = "steam";

/// Legacy unscoped keyring slot used by pre-4.0 releases for OpenAI-compatible providers.
pub const LEGACY_OPENAI: &str = "openai-compatible";

/// Which provider and origin a key belongs to, as stored in the keyring.
/// OpenAI-compatible providers are isolated per normalized `scheme://host[:port]`
/// origin so switching endpoints never reuses an existing Bearer token.
pub fn kind(provider: &Provider) -> String {
    match provider {
        Provider::Anthropic { .. } => "anthropic".to_owned(),
        Provider::OpenAiCompatible { base_url, .. } => match crate::merge::ai::normalized_origin(base_url) {
            Some(origin) => format!("openai-compatible:{origin}"),
            None => "openai-compatible:invalid".to_owned(),
        },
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
    use std::sync::Mutex;

    use futures_lite::future::block_on;

    static LOCK: Mutex<()> = Mutex::new(());

    fn label(kind: &str) -> String {
        if let Some(origin) = kind.strip_prefix("openai-compatible:") {
            return format!("DrukhalManager OpenAI-compatible API key ({origin})");
        }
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

    async fn read_matching(keyring: &oo7::Keyring, kind: &str) -> Result<Vec<String>, oo7::Error> {
        let mut found = Vec::new();
        for item in keyring.search_items(&attributes(kind)).await? {
            let secret = item.secret().await?;
            let value = String::from_utf8_lossy(secret.as_bytes()).trim().to_owned();
            if !value.is_empty() {
                found.push(value);
            }
        }
        Ok(found)
    }

    pub fn get(kind: &str) -> Result<Option<String>, String> {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let keyring = keyring()?;
        block_on(read_matching(&keyring, kind))
            .map(|items| items.into_iter().next())
            .map_err(|e: oo7::Error| tf!("Could not read the API key from the keyring: {error}", error = e))
    }

    pub fn set(kind: &str, key: &str) -> Result<(), String> {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let keyring_err = |e: oo7::Error| tf!("No system keyring is available ({error})", error = e);
        let save_err = |e: oo7::Error| tf!("Could not save the API key in the keyring: {error}", error = e);
        let keyring = keyring()?;
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return block_on(keyring.delete(&attributes(kind))).map_err(save_err);
        }
        block_on(async {
            keyring.create_item(&label(kind), &attributes(kind), trimmed, true).await.map_err(save_err)?;
            let verify = oo7::Keyring::new().await.map_err(keyring_err)?;
            verify.unlock().await.map_err(keyring_err)?;
            let stored = read_matching(&verify, kind).await.map_err(save_err)?;
            if !stored.iter().any(|s| s == trimmed) {
                crate::diagnostics::log!("secrets", "Keyring did not retain saved {kind} key on read-back");
                return Err(t!("The keyring didn't keep the saved key"));
            }
            if stored.len() > 1 {
                verify.delete(&attributes(kind)).await.map_err(save_err)?;
                verify.create_item(&label(kind), &attributes(kind), trimmed, true).await.map_err(save_err)?;
            }
            Ok(())
        })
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
    #[test]
    fn openai_keyring_kinds_are_isolated_per_origin() {
        use super::Provider;
        use crate::merge::ai::OpenAiApi;
        let or_default = Provider::OpenAiCompatible {
            base_url: "https://openrouter.ai/api/v1".into(),
            model: "m".into(),
            api_key: String::new(),
            api: OpenAiApi::ChatCompletions,
        };
        let or_upper_port = Provider::OpenAiCompatible {
            base_url: "https://OPENROUTER.AI:443/v2".into(),
            model: "m".into(),
            api_key: String::new(),
            api: OpenAiApi::ChatCompletions,
        };
        let openai = Provider::OpenAiCompatible {
            base_url: "https://api.openai.com/v1".into(),
            model: "m".into(),
            api_key: String::new(),
            api: OpenAiApi::ChatCompletions,
        };
        let openai_responses = Provider::OpenAiCompatible {
            base_url: "https://api.openai.com/v1".into(),
            model: "m".into(),
            api_key: String::new(),
            api: OpenAiApi::Responses,
        };
        let ollama = Provider::OpenAiCompatible {
            base_url: "http://localhost:11434/v1".into(),
            model: "m".into(),
            api_key: String::new(),
            api: OpenAiApi::ChatCompletions,
        };
        let lmstudio = Provider::OpenAiCompatible {
            base_url: "http://localhost:1234/v1".into(),
            model: "m".into(),
            api_key: String::new(),
            api: OpenAiApi::ChatCompletions,
        };
        let cleartext_remote = Provider::OpenAiCompatible {
            base_url: "http://example.com/v1".into(),
            model: "m".into(),
            api_key: String::new(),
            api: OpenAiApi::ChatCompletions,
        };

        assert_eq!(super::kind(&or_default), "openai-compatible:https://openrouter.ai");
        assert_eq!(super::kind(&or_default), super::kind(&or_upper_port));
        assert_eq!(super::kind(&openai), super::kind(&openai_responses));
        assert_ne!(super::kind(&or_default), super::kind(&openai));
        assert_ne!(super::kind(&ollama), super::kind(&lmstudio));
        assert_eq!(super::kind(&cleartext_remote), "openai-compatible:invalid");
        assert_eq!(super::kind(&Provider::claude("k")), "anthropic");
    }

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
