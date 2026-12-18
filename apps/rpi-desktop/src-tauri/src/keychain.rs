//! OS Keychain storage for remote `rpi serve` profile Bearer tokens.
//!
//! Tokens are stored exclusively in the operating system credential store (macOS Keychain,
//! Linux Secret Service, Windows Credential Manager) and never written to `$RPI_HOME/desktop.json`.

use crate::error::DesktopError;
use keyring::{Entry, Error as KeyringError};

const SERVICE_NAME: &str = "dev.rpi.desktop.profiles";

fn entry_for(profile_id: &str) -> Result<Entry, DesktopError> {
    let account = format!("profile:{profile_id}:bearer_token");
    Entry::new(SERVICE_NAME, &account).map_err(|err| DesktopError::Keychain(err.to_string()))
}

/// Saves or updates the Bearer token for `profile_id` in the OS keychain.
pub fn save_token(profile_id: &str, token: &str) -> Result<(), DesktopError> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return delete_token(profile_id);
    }
    entry_for(profile_id)?
        .set_password(trimmed)
        .map_err(|err| DesktopError::Keychain(err.to_string()))
}

/// Loads the Bearer token for `profile_id` from the OS keychain, returning `Ok(None)` when absent.
pub fn load_token(profile_id: &str) -> Result<Option<String>, DesktopError> {
    match entry_for(profile_id)?.get_password() {
        Ok(secret) if !secret.is_empty() => Ok(Some(secret)),
        Ok(_) | Err(KeyringError::NoEntry) => Ok(None),
        Err(err) => Err(DesktopError::Keychain(err.to_string())),
    }
}

/// Deletes any stored Bearer token for `profile_id` from the OS keychain.
pub fn delete_token(profile_id: &str) -> Result<(), DesktopError> {
    match entry_for(profile_id)?.delete_credential() {
        Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
        Err(err) => Err(DesktopError::Keychain(err.to_string())),
    }
}

/// Returns `true` when a non-empty Bearer token is stored for `profile_id`.
#[must_use]
pub fn has_token(profile_id: &str) -> bool {
    matches!(load_token(profile_id), Ok(Some(_)))
}
