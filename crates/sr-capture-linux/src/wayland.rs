//! Wayland capture backend (Linux only).
//!
//! Uses xdg-desktop-portal ScreenCast to obtain a PipeWire node id and a
//! restore token. PipeWire frame capture itself is not yet wired up; the
//! backend performs the portal handshake and reports the negotiated node id.

use smallvec::SmallVec;
use std::collections::BTreeMap;
use std::fs;
use std::fs::OpenOptions;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use zbus::blocking::Connection;
use zbus::blocking::Proxy;
use zvariant::OwnedValue;

use sr_core::{CaptureCaps, CaptureConfig, CapturedFrame, CursorMode, Error, PixelFormat, Result};

use crate::backend::Backend;
use crate::pipewire::PipeWireRuntime;

/// Select a PipeWire node id from the negotiated stream list.
///
/// `display_id` of 0 (or unknown) picks the first stream.
#[inline]
pub fn select_node(node_ids: &[u32], display_id: u32) -> Option<u32> {
    if node_ids.is_empty() {
        return None;
    }
    if display_id == 0 {
        return node_ids.first().copied();
    }
    node_ids
        .iter()
        .copied()
        .find(|&n| n == display_id)
        .or_else(|| node_ids.first().copied())
}

fn restore_token_path() -> PathBuf {
    if let Ok(p) = std::env::var("SUPERREMOTE_RESTORE_TOKEN") {
        return PathBuf::from(p);
    }
    let base = std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".cache")
        });
    base.join("superremote").join("restore_token")
}

fn load_restore_token(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .filter(|s| s.len() <= 4096)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn save_restore_token(path: &Path, tok: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
        // Best effort: restrict the cache directory to the current user.
        let _ = fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    // Write the token with owner-only permissions; it is a capability.
    if let Ok(mut f) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
    {
        use std::io::Write;
        let _ = f.write_all(tok.as_bytes());
        let _ = fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

fn owned_str(s: &str) -> OwnedValue {
    OwnedValue::from(zvariant::Str::from(s))
}

fn owned_u32(v: u32) -> OwnedValue {
    OwnedValue::from(v)
}

fn owned_bool(v: bool) -> OwnedValue {
    OwnedValue::from(v)
}

/// Wayland capture backend (xdg-desktop-portal + PipeWire).
///
/// # Examples
///
/// ```ignore
/// use sr_capture_linux::WaylandBackend;
/// let b = WaylandBackend::new();
/// ```
pub struct WaylandBackend {
    cursor_mode: CursorMode,
    started: bool,
    node_id: Option<u32>,
    node_ids: SmallVec<[u32; 4]>,
    display_id: u32,
    restore_token: Option<Box<str>>,
    pipewire: Option<PipeWireRuntime>,
}

impl WaylandBackend {
    /// Create a new Wayland backend.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use sr_capture_linux::WaylandBackend;
    /// let b = WaylandBackend::new();
    /// ```
    pub fn new() -> Self {
        WaylandBackend {
            cursor_mode: CursorMode::Separate,
            started: false,
            node_id: None,
            node_ids: SmallVec::new(),
            display_id: 0,
            restore_token: load_restore_token(&restore_token_path()).map(String::into_boxed_str),
            pipewire: None,
        }
    }

    /// Return the negotiated primary node id, if any.
    pub fn node_id(&self) -> Option<u32> {
        self.node_id
    }

    /// Return all negotiated node ids.
    pub fn node_ids(&self) -> &[u32] {
        &self.node_ids
    }

    /// True when a PipeWire runtime was successfully initialised.
    pub fn pipewire_available(&self) -> bool {
        self.pipewire.is_some()
    }

    fn portal_handshake(&mut self) -> Result<u32> {
        let conn =
            Connection::session().map_err(|e| Error::platform(format!("session bus: {e}")))?;

        // CreateSession
        let mut opts: BTreeMap<String, OwnedValue> = BTreeMap::new();
        opts.insert("handle_token".to_string(), owned_str("superremote"));
        if let Some(tok) = &self.restore_token {
            opts.insert("restore_token".to_string(), owned_str(tok));
        }
        let reply = conn
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.ScreenCast"),
                "CreateSession",
                &opts,
            )
            .map_err(|e| Error::platform(format!("CreateSession: {e}")))?;
        let (session_handle,): (zvariant::OwnedObjectPath,) = reply
            .body()
            .deserialize()
            .map_err(|e| Error::platform(format!("CreateSession body: {e}")))?;
        let session_path = session_handle.to_string();

        // SelectSources
        let mut sel_opts: BTreeMap<String, OwnedValue> = BTreeMap::new();
        sel_opts.insert("types".to_string(), owned_u32(1)); // monitor
        sel_opts.insert("multiple".to_string(), owned_bool(false));
        let sel_reply = conn
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.ScreenCast"),
                "SelectSources",
                &(session_path.clone(), sel_opts),
            )
            .map_err(|e| Error::platform(format!("SelectSources: {e}")))?;
        let (sel_request,): (zvariant::OwnedObjectPath,) = sel_reply
            .body()
            .deserialize()
            .map_err(|e| Error::platform(format!("SelectSources body: {e}")))?;

        // Wait for Response on sel_request
        let proxy = Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            sel_request.to_string(),
            "org.freedesktop.portal.Request",
        )
        .map_err(|e| Error::platform(format!("proxy: {e}")))?;
        let mut iter = proxy
            .receive_signal("Response")
            .map_err(|e| Error::platform(format!("receive_signal: {e}")))?;
        let msg = iter
            .next()
            .ok_or_else(|| Error::platform("no SelectSources response"))?;
        // body: (response: u, results: a{sv})
        let (response, results): (u32, BTreeMap<String, OwnedValue>) = msg
            .body()
            .deserialize()
            .map_err(|e| Error::platform(format!("sel response body: {e}")))?;
        if response != 0 {
            return Err(Error::permission_denied("select sources denied"));
        }
        let _ = results;

        // Start
        let start_opts: BTreeMap<String, OwnedValue> = BTreeMap::new();
        let start_reply = conn
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.ScreenCast"),
                "Start",
                &(session_path.clone(), String::new(), start_opts),
            )
            .map_err(|e| Error::platform(format!("Start: {e}")))?;
        let (start_request,): (zvariant::OwnedObjectPath,) = start_reply
            .body()
            .deserialize()
            .map_err(|e| Error::platform(format!("Start body: {e}")))?;

        let proxy2 = Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            start_request.to_string(),
            "org.freedesktop.portal.Request",
        )
        .map_err(|e| Error::platform(format!("proxy2: {e}")))?;
        let mut iter2 = proxy2
            .receive_signal("Response")
            .map_err(|e| Error::platform(format!("receive_signal2: {e}")))?;
        let msg2 = iter2
            .next()
            .ok_or_else(|| Error::platform("no Start response"))?;
        let (response2, results2): (u32, BTreeMap<String, OwnedValue>) = msg2
            .body()
            .deserialize()
            .map_err(|e| Error::platform(format!("start response body: {e}")))?;
        if response2 != 0 {
            return Err(Error::permission_denied("start denied"));
        }

        // Parse streams: results["streams"] is an array of (node_id, properties).
        let mut node_ids: SmallVec<[u32; 4]> = SmallVec::new();
        if let Some(v) = results2.get("streams") {
            if let Ok(streams) = Vec::<(u32, zvariant::Dict)>::try_from(v.clone()) {
                for (nid, _) in streams {
                    node_ids.push(nid);
                }
            }
        }
        self.node_ids = node_ids.clone();
        let node_id = select_node(&node_ids, self.display_id);

        // Restore token
        if let Some(v) = results2.get("restore_token") {
            if let Ok(tok) = String::try_from(v.clone()) {
                save_restore_token(&restore_token_path(), &tok);
                self.restore_token = Some(tok.into_boxed_str());
            }
        }

        node_id.ok_or_else(|| Error::platform("no stream node id"))
    }
}

impl Default for WaylandBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// Enumerate portal streams from the last handshake (if any).
///
/// # Examples
///
/// ```ignore
/// let displays = sr_capture_linux::wayland::list_displays().unwrap_or_default();
/// ```
pub fn list_displays() -> sr_core::Result<Vec<crate::DisplayInfo>> {
    // The portal handshake happens at start(); before that there is no stream.
    Ok(Vec::new())
}

impl Backend for WaylandBackend {
    fn kind(&self) -> crate::backend::BackendKind {
        crate::backend::BackendKind::Wayland
    }
    fn name(&self) -> &'static str {
        "wayland-portal"
    }
    fn caps(&self) -> CaptureCaps {
        CaptureCaps {
            backend: "wayland-portal",
            max_width: 0,
            max_height: 0,
            formats: vec![PixelFormat::Bgra8],
            zero_copy: true,
            damage: false,
            cursor: false,
            audio: false,
        }
    }
    fn start(&mut self, config: &CaptureConfig) -> Result<()> {
        if self.started {
            return Err(Error::invalid_state("already started"));
        }
        config.validate()?;
        self.display_id = config.display_id.unwrap_or(0);
        self.cursor_mode = config.cursor;
        let node = self.portal_handshake()?;
        self.node_id = Some(node);
        // Best-effort: initialise PipeWire so frame capture can be attempted.
        // Failure is non-fatal; `next_frame` reports `Unsupported`.
        if crate::pipewire::is_available() {
            self.pipewire = crate::pipewire::PipeWireRuntime::new().ok();
        }
        self.started = true;
        Ok(())
    }
    fn next_frame(&mut self, _timeout: Duration) -> Result<Option<CapturedFrame>> {
        if !self.started {
            return Err(Error::invalid_state("not started"));
        }
        // PipeWire frame extraction is the remaining runtime work; the portal
        // handshake and node id are already negotiated. Report `Unsupported`
        // (not a panic) so the host can treat the backend as unavailable.
        if self.pipewire.is_none() {
            return Err(Error::unsupported(
                "libpipewire-0.3.so not available or failed to initialise",
            ));
        }
        Err(Error::unsupported(
            "wayland pipewire stream capture not yet implemented",
        ))
    }
    fn stop(&mut self) -> Result<()> {
        self.pipewire = None;
        self.started = false;
        Ok(())
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use crate::backend::Backend;

    #[test]
    fn not_started_errors() {
        let mut b = WaylandBackend::new();
        assert!(b.next_frame(std::time::Duration::from_millis(1)).is_err());
        assert!(b.stop().is_ok());
    }

    #[test]
    fn default_and_caps() {
        let b = WaylandBackend::new();
        let c = b.caps();
        assert_eq!(b.kind(), crate::backend::BackendKind::Wayland);
        assert_eq!(b.name(), "wayland-portal");
        assert_eq!(c.backend, "wayland-portal");
        assert!(c.zero_copy);
        assert!(!c.damage);
        assert!(!b.pipewire_available());
        assert!(b.node_id().is_none());
        assert!(b.node_ids().is_empty());
    }

    #[test]
    fn default_trait_matches_new() {
        let a = WaylandBackend::default();
        let b = WaylandBackend::new();
        assert_eq!(a.kind(), b.kind());
    }

    #[test]
    fn next_frame_unsupported_after_fake_start() {
        // Without a real portal, start() fails; ensure we handle that gracefully.
        let mut b = WaylandBackend::new();
        let cfg = CaptureConfig::default();
        if b.start(&cfg).is_ok() {
            let r = b.next_frame(std::time::Duration::from_millis(1));
            assert!(matches!(r, Err(Error::Unsupported(_))));
            assert!(b.stop().is_ok());
        }
    }

    #[test]
    fn invalid_config_rejected() {
        let mut b = WaylandBackend::new();
        let cfg = CaptureConfig {
            fps: 0,
            ..CaptureConfig::default()
        };
        assert!(b.start(&cfg).is_err());
    }
}

#[cfg(test)]
mod node_selection_tests {
    use super::*;

    #[test]
    fn select_node_picks_first_for_zero() {
        let ids = vec![10, 20, 30];
        assert_eq!(select_node(&ids, 0), Some(10));
    }

    #[test]
    fn select_node_picks_requested() {
        let ids = vec![10, 20, 30];
        assert_eq!(select_node(&ids, 20), Some(20));
    }

    #[test]
    fn select_node_falls_back_to_first() {
        let ids = vec![10, 20, 30];
        assert_eq!(select_node(&ids, 999), Some(10));
    }

    #[test]
    fn select_node_empty() {
        assert_eq!(select_node(&[], 5), None);
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use crate::backend::Backend;

    #[test]
    #[ignore = "requires a portal/PipeWire session; run with cargo test -p sr-capture-linux -- --ignored"]
    fn start_reports_unsupported_or_ok() {
        let mut b = WaylandBackend::new();
        let cfg = CaptureConfig::default();
        let r = b.start(&cfg);
        if r.is_ok() {
            let _ = b.next_frame(std::time::Duration::from_millis(10));
            let _ = b.stop();
        }
    }
}

#[cfg(test)]
mod restore_token_tests {
    use super::*;

    #[test]
    fn save_and_load_restore_token() {
        let dir = std::env::temp_dir().join("sr-capture-linux-test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("restore_token");
        save_restore_token(&path, "secret-token");
        assert_eq!(load_restore_token(&path).as_deref(), Some("secret-token"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn load_restore_token_rejects_oversized_file() {
        let dir = std::env::temp_dir().join("sr-capture-linux-test-oversize");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("restore_token");
        let big = "a".repeat(8192);
        std::fs::write(&path, big).unwrap();
        assert!(load_restore_token(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }
}
