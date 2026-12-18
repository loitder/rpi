//! Desktop host state, connection profiles, and pure-UI `$RPI_HOME/desktop.json` persistence.

use crate::{daemon, error::DesktopError, keychain};
use rpi_client::Client;
use rpi_config::RpiHome;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};
use tokio::{
    sync::{Mutex, RwLock},
    task::JoinHandle,
};

/// Built-in default profile identifier representing the shared local daemon.
pub const LOCAL_PROFILE_ID: &str = "local";

/// Transport kind of a saved desktop connection profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileKind {
    /// Managed local daemon (`unix://$RPI_HOME/run/rpi.sock`) with auto-spawn & restart.
    LocalDaemon,
    /// Custom Unix domain socket endpoint (`unix:///path/to/rpi.sock`).
    Unix,
    /// Remote HTTP or HTTPS `rpi serve` endpoint (`https://host:4096`).
    Http,
}

/// Persisted connection profile stored in `$RPI_HOME/desktop.json` (never contains secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionProfile {
    /// Stable profile identifier (`"local"` for the built-in local daemon).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Profile transport kind.
    pub kind: ProfileKind,
    /// Explicit endpoint URI (`None` for [`ProfileKind::LocalDaemon`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

/// Frontend-safe connection profile DTO augmented with keychain token presence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionProfileView {
    pub id: String,
    pub name: String,
    pub kind: ProfileKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    pub has_token: bool,
}

impl ConnectionProfile {
    /// Returns the built-in local daemon profile.
    #[must_use]
    pub fn local_daemon() -> Self {
        Self {
            id: LOCAL_PROFILE_ID.into(),
            name: "Local Daemon".into(),
            kind: ProfileKind::LocalDaemon,
            endpoint: None,
        }
    }

    /// Projects this profile into a secret-free frontend view.
    #[must_use]
    pub fn to_view(&self, home: &RpiHome) -> ConnectionProfileView {
        let endpoint = match self.kind {
            ProfileKind::LocalDaemon => Some(home.daemon_socket_endpoint()),
            ProfileKind::Unix | ProfileKind::Http => self.endpoint.clone(),
        };
        let has_token = match self.kind {
            ProfileKind::LocalDaemon => false,
            ProfileKind::Unix | ProfileKind::Http => keychain::has_token(&self.id),
        };
        ConnectionProfileView {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind,
            endpoint,
            has_token,
        }
    }
}

/// Color scheme preference for the desktop UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// Curated light palette preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LightThemePreset {
    #[default]
    Paper,
    Clean,
}

/// Curated dark palette preset (low-glare soft charcoal/slate, never pure black).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DarkThemePreset {
    #[default]
    Graphite,
    Slate,
}

/// Accent color preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentPreset {
    #[default]
    Blue,
    Indigo,
    Emerald,
    Amber,
    Rose,
    Neutral,
}

/// Typography scale for prose and UI density.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontSizePreset {
    Compact,
    #[default]
    Default,
    Comfortable,
}

/// Maximum horizontal reading width for the conversation timeline and composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentWidthPreset {
    #[default]
    Standard,
    Wide,
}

/// Composer submit keybinding preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendShortcut {
    #[default]
    Enter,
    ModEnter,
}

/// Pure UI state persisted exclusively to `$RPI_HOME/desktop.json` (never mixed with `config.toml`
/// or `workspaces.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopPreferences {
    /// Manually pinned empty workspace directory paths added via the native folder picker.
    #[serde(default)]
    pub pinned_workspaces: Vec<String>,
    /// Whether the left sidebar is collapsed.
    #[serde(default)]
    pub sidebar_collapsed: bool,
    /// Whether the right pluggable surface drawer is open (collapsed by default in Stage 1).
    #[serde(default)]
    pub right_surface_open: bool,
    /// Last active right surface tab identifier (`"inspector"` or `"tree"`).
    #[serde(default = "default_surface_tab")]
    pub right_surface_tab: String,
    /// Right surface width in CSS pixels.
    #[serde(default = "default_surface_width")]
    pub right_surface_width: u32,
    /// Whether quitting the desktop app should gracefully stop an idle local daemon (default `false`).
    #[serde(default)]
    pub stop_idle_daemon_on_exit: bool,
    /// Active connection profile identifier.
    #[serde(default = "default_profile_id")]
    pub active_profile_id: String,
    /// Saved connection profiles (always includes the built-in `"local"` profile).
    #[serde(default = "default_profiles")]
    pub profiles: Vec<ConnectionProfile>,
    /// Theme color mode (`system` / `light` / `dark`).
    #[serde(default)]
    pub theme_mode: ThemeMode,
    /// Light theme palette preset (`paper` / `clean`).
    #[serde(default)]
    pub light_theme: LightThemePreset,
    /// Dark theme palette preset (`graphite` / `slate`).
    #[serde(default)]
    pub dark_theme: DarkThemePreset,
    /// Accent color preset.
    #[serde(default)]
    pub accent: AccentPreset,
    /// Reading typography scale (`compact` / `default` / `comfortable`).
    #[serde(default)]
    pub font_size: FontSizePreset,
    /// Conversation column max-width (`standard` / `wide`).
    #[serde(default)]
    pub content_width: ContentWidthPreset,
    /// Composer submit shortcut (`enter` / `mod_enter`).
    #[serde(default)]
    pub send_shortcut: SendShortcut,
    /// Whether reasoning items expand automatically by default.
    #[serde(default)]
    pub default_expand_reasoning: bool,
    /// Whether tool call cards expand automatically by default.
    #[serde(default)]
    pub default_expand_tools: bool,
    /// Send native OS notification when a background session requests approval.
    #[serde(default = "default_true")]
    pub notify_on_approval: bool,
    /// Send native OS notification when a background run finishes.
    #[serde(default = "default_true")]
    pub notify_on_run_complete: bool,
}

fn default_surface_tab() -> String {
    "inspector".into()
}

const fn default_surface_width() -> u32 {
    360
}

const fn default_true() -> bool {
    true
}

fn default_profile_id() -> String {
    LOCAL_PROFILE_ID.into()
}

fn default_profiles() -> Vec<ConnectionProfile> {
    vec![ConnectionProfile::local_daemon()]
}

impl Default for DesktopPreferences {
    fn default() -> Self {
        Self {
            pinned_workspaces: Vec::new(),
            sidebar_collapsed: false,
            right_surface_open: false,
            right_surface_tab: default_surface_tab(),
            right_surface_width: default_surface_width(),
            stop_idle_daemon_on_exit: false,
            active_profile_id: default_profile_id(),
            profiles: default_profiles(),
            theme_mode: ThemeMode::default(),
            light_theme: LightThemePreset::default(),
            dark_theme: DarkThemePreset::default(),
            accent: AccentPreset::default(),
            font_size: FontSizePreset::default(),
            content_width: ContentWidthPreset::default(),
            send_shortcut: SendShortcut::default(),
            default_expand_reasoning: false,
            default_expand_tools: false,
            notify_on_approval: true,
            notify_on_run_complete: true,
        }
    }
}

impl DesktopPreferences {
    /// Loads preferences from `$RPI_HOME/desktop.json`, returning defaults when absent or corrupt.
    #[must_use]
    pub fn load_or_default(path: &Path) -> Self {
        let mut prefs = fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default();
        prefs.ensure_invariants();
        prefs
    }

    /// Saves preferences atomically to `$RPI_HOME/desktop.json`.
    pub fn save(&self, path: &Path) -> Result<(), DesktopError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| DesktopError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|err| DesktopError::Runtime(format!("serializing desktop.json: {err}")))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, format!("{body}\n")).map_err(|source| DesktopError::Io {
            path: tmp.clone(),
            source,
        })?;
        fs::rename(&tmp, path).map_err(|source| DesktopError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    /// Guarantees the built-in `"local"` profile exists and `active_profile_id` is valid.
    pub fn ensure_invariants(&mut self) {
        if !self.profiles.iter().any(|p| p.id == LOCAL_PROFILE_ID) {
            self.profiles.insert(0, ConnectionProfile::local_daemon());
        }
        if !self.profiles.iter().any(|p| p.id == self.active_profile_id) {
            self.active_profile_id = LOCAL_PROFILE_ID.into();
        }
    }
}

/// Active connection handle shared across all Tauri commands.
#[derive(Clone)]
pub struct ActiveConnection {
    pub client: Client,
    pub profile_id: String,
    pub profile_name: String,
    pub kind: ProfileKind,
    pub endpoint: String,
}

/// Serializable connection snapshot returned to the frontend on connect/switch.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionSnapshot {
    pub connected: bool,
    pub profile_id: String,
    pub profile_name: String,
    pub kind: ProfileKind,
    pub endpoint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    pub loaded_sessions: usize,
}

/// Shared Tauri managed application state.
pub struct DesktopState {
    pub home: RpiHome,
    pub active: RwLock<Option<ActiveConnection>>,
    pub prefs: RwLock<DesktopPreferences>,
    pub event_stream_task: Mutex<Option<JoinHandle<()>>>,
}

impl DesktopState {
    /// Initializes desktop state from discovered `$RPI_HOME`.
    pub fn discover() -> Result<Self, DesktopError> {
        let home = RpiHome::discover().ok_or(DesktopError::MissingHome)?;
        let prefs = DesktopPreferences::load_or_default(&home.desktop_state_file());
        Ok(Self {
            home,
            active: RwLock::new(None),
            prefs: RwLock::new(prefs),
            event_stream_task: Mutex::new(None),
        })
    }

    /// Returns a clone of the currently connected [`Client`], or [`DesktopError::NotConnected`].
    pub async fn client(&self) -> Result<Client, DesktopError> {
        self.active
            .read()
            .await
            .as_ref()
            .map(|conn| conn.client.clone())
            .ok_or(DesktopError::NotConnected)
    }

    /// Connects (or reconnects) to the requested `profile_id` and stores the live client.
    pub async fn connect_profile(
        &self,
        profile_id: &str,
    ) -> Result<ConnectionSnapshot, DesktopError> {
        let profile = {
            let prefs = self.prefs.read().await;
            prefs
                .profiles
                .iter()
                .find(|p| p.id == profile_id)
                .cloned()
                .ok_or_else(|| {
                    DesktopError::InvalidInput(format!("unknown connection profile `{profile_id}`"))
                })?
        };

        let (client, endpoint) = match profile.kind {
            ProfileKind::LocalDaemon => {
                let client = daemon::connect_local_daemon(&self.home).await?;
                (client, self.home.daemon_socket_endpoint())
            }
            ProfileKind::Unix | ProfileKind::Http => {
                let endpoint = profile.endpoint.clone().ok_or_else(|| {
                    DesktopError::InvalidInput("profile is missing an endpoint URL".into())
                })?;
                let token = keychain::load_token(&profile.id)?;
                let client = Client::connect(&endpoint, token)?;
                (client, endpoint)
            }
        };

        let info = client.info().await?;

        {
            let mut active = self.active.write().await;
            *active = Some(ActiveConnection {
                client,
                profile_id: profile.id.clone(),
                profile_name: profile.name.clone(),
                kind: profile.kind,
                endpoint: endpoint.clone(),
            });
        }

        // Persist active profile selection.
        {
            let mut prefs = self.prefs.write().await;
            prefs.active_profile_id = profile.id.clone();
            let _ = prefs.save(&self.home.desktop_state_file());
        }

        Ok(ConnectionSnapshot {
            connected: true,
            profile_id: profile.id,
            profile_name: profile.name,
            kind: profile.kind,
            endpoint,
            server_version: Some(info.version),
            protocol_version: Some(info.protocol_version),
            loaded_sessions: info.loaded_sessions,
        })
    }

    /// Stops any currently running global event forwarding task.
    pub async fn abort_event_stream(&self) {
        let mut guard = self.event_stream_task.lock().await;
        if let Some(handle) = guard.take() {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_preferences_round_trip_and_preserve_local_profile_invariant() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");

        let mut prefs = DesktopPreferences::default();
        prefs.pinned_workspaces.push("/tmp/demo".into());
        prefs.right_surface_open = true;
        prefs.profiles.push(ConnectionProfile {
            id: "remote-1".into(),
            name: "Staging".into(),
            kind: ProfileKind::Http,
            endpoint: Some("https://staging.example.com:4096".into()),
        });
        prefs.save(&path).unwrap();

        let loaded = DesktopPreferences::load_or_default(&path);
        assert_eq!(loaded.pinned_workspaces, vec!["/tmp/demo"]);
        assert!(loaded.right_surface_open);
        assert_eq!(loaded.profiles.len(), 2);
        assert_eq!(loaded.profiles[0].id, LOCAL_PROFILE_ID);
        assert_eq!(loaded.theme_mode, ThemeMode::System);
        assert_eq!(loaded.light_theme, LightThemePreset::Paper);
        assert_eq!(loaded.dark_theme, DarkThemePreset::Graphite);
        assert!(loaded.notify_on_approval);
        assert!(loaded.notify_on_run_complete);
    }

    #[test]
    fn desktop_preferences_deserializes_legacy_json_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        fs::write(
            &path,
            r#"{"sidebarCollapsed":true,"rightSurfaceWidth":400}"#,
        )
        .unwrap();

        let loaded = DesktopPreferences::load_or_default(&path);
        assert!(loaded.sidebar_collapsed);
        assert_eq!(loaded.right_surface_width, 400);
        assert_eq!(loaded.theme_mode, ThemeMode::System);
        assert_eq!(loaded.dark_theme, DarkThemePreset::Graphite);
        assert_eq!(loaded.send_shortcut, SendShortcut::Enter);
        assert!(loaded.notify_on_approval);
    }
}
