//! Persistent Chromium profile & Google Account sign-in launcher for the
//! YouTube Music web bridge extension.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use tracing::debug;

pub const YTM_SIGNIN_URL: &str =
    "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F";
pub const YTM_HOME_URL: &str = "https://music.youtube.com";

fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

/// Resolves the persistent Chromium `--user-data-dir` path for YouTube Music auth.
pub fn resolve_profile_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("GX470_CHROMIUM_PROFILE")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom.trim());
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join(".local/share/gx470/chromium-profile")
}

/// Resolves the unpacked `ytm-bridge` Chromium extension directory.
pub fn resolve_extension_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("GX470_YTM_EXT_DIR")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom.trim());
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("../share/gx470/ytm-bridge"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("gx470/chromium-ext/ytm-bridge"));
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../gx470/chromium-ext/ytm-bridge"));
    candidates.push(PathBuf::from("/opt/gx470/gx470/chromium-ext/ytm-bridge"));

    for cand in &candidates {
        if cand.join("manifest.json").is_file() {
            return cand.canonicalize().unwrap_or_else(|_| cand.clone());
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("gx470/chromium-ext/ytm-bridge"))
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Detects Chromium or Google Chrome on the local host (Pi Linux or macOS).
pub fn detect_chromium_binary() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("GX470_CHROMIUM_BIN")
        && !custom.trim().is_empty()
    {
        let raw = custom.trim();
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p);
        }
        if let Some(in_path) = find_in_path(raw) {
            return Some(in_path);
        }
    }

    for name in ["chromium", "chromium-browser", "google-chrome"] {
        if let Some(p) = find_in_path(name) {
            return Some(p);
        }
    }

    for fixed in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome",
    ] {
        let p = Path::new(fixed);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }

    None
}

/// Configuration for launching Chromium with the persistent YTM profile and extension.
#[derive(Debug, Clone)]
pub struct YtmAuthConfig {
    pub profile_dir: PathBuf,
    pub extension_dir: PathBuf,
    pub chromium_bin: Option<PathBuf>,
}

impl Default for YtmAuthConfig {
    fn default() -> Self {
        Self {
            profile_dir: resolve_profile_dir(),
            extension_dir: resolve_extension_dir(),
            chromium_bin: detect_chromium_binary(),
        }
    }
}

impl YtmAuthConfig {
    /// Returns true if Chromium has already written persistent cookies in `profile_dir`.
    pub fn has_saved_profile(&self) -> bool {
        self.profile_dir.join("Default/Cookies").is_file()
            || self.profile_dir.join("Default/Network/Cookies").is_file()
    }

    /// Builds Chromium CLI flags for Google sign-in (`sign_in_mode = true`) or playback mode.
    pub fn build_chromium_args(&self, sign_in_mode: bool) -> Vec<String> {
        let mut args = vec![format!("--user-data-dir={}", self.profile_dir.display())];
        if self.extension_dir.is_dir() {
            args.push(format!("--load-extension={}", self.extension_dir.display()));
        }
        args.extend([
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            "--autoplay-policy=no-user-gesture-required".to_string(),
            "--disable-features=MediaSessionService".to_string(),
        ]);

        #[cfg(target_os = "linux")]
        {
            args.extend([
                "--ozone-platform-hint=auto".to_string(),
                "--use-gl=angle".to_string(),
                "--use-angle=gles".to_string(),
                "--ignore-gpu-blocklist".to_string(),
            ]);
        }

        if sign_in_mode {
            args.push("--window-size=960,1280".to_string());
            args.push(format!("--app={YTM_SIGNIN_URL}"));
        } else {
            args.push(format!("--app={YTM_HOME_URL}"));
        }
        args
    }
}

struct AuthInner {
    cfg: YtmAuthConfig,
    child: Option<Child>,
}

/// Manages Chromium authentication launches and focus transitions for YouTube Music.
#[derive(Clone)]
pub struct YtmAuthManager {
    inner: Arc<Mutex<AuthInner>>,
}

impl YtmAuthManager {
    pub fn new(cfg: YtmAuthConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(AuthInner { cfg, child: None })),
        }
    }

    /// Never launches real Chromium windows under tests or when `GX470_AUTH_DISABLE_LAUNCH=1`.
    pub fn is_launch_disabled() -> bool {
        cfg!(test) || env_truthy("GX470_AUTH_DISABLE_LAUNCH")
    }

    pub fn has_saved_profile(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.cfg.has_saved_profile())
            .unwrap_or(false)
    }

    pub fn launch_browser(&self, sign_in_mode: bool) -> Result<String, String> {
        if Self::is_launch_disabled() {
            return Ok(if sign_in_mode {
                "Google Sign-In triggered (browser launch disabled in test mode)".to_string()
            } else {
                "Connecting saved YouTube Music session (launch disabled)".to_string()
            });
        }

        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "Auth manager lock poisoned".to_string())?;
        if let Some(child) = inner.child.as_mut()
            && let Ok(Some(_)) = child.try_wait()
        {
            inner.child = None;
        }

        let bin = inner
            .cfg
            .chromium_bin
            .clone()
            .or_else(detect_chromium_binary)
            .ok_or_else(|| {
                "Chromium/Chrome not found — install chromium or set GX470_CHROMIUM_BIN".to_string()
            })?;

        if let Err(err) = std::fs::create_dir_all(&inner.cfg.profile_dir) {
            return Err(format!("Failed to prepare Chromium profile dir: {err}"));
        }

        let args = inner.cfg.build_chromium_args(sign_in_mode);
        let child = Command::new(&bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("Failed to launch browser ({}): {err}", bin.display()))?;

        inner.child = Some(child);
        Ok(if sign_in_mode {
            "Complete Google Sign-In in the browser window".to_string()
        } else {
            "Launching saved YouTube Music session…".to_string()
        })
    }

    /// Best-effort brings the GX 470 window back to front once sign-in completes.
    pub fn focus_ui_window(&self) {
        if Self::is_launch_disabled() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let script = format!(
                "tell application \"System Events\" to set frontmost of first process whose unix id is {} to true",
                std::process::id()
            );
            let _ = Command::new("osascript")
                .args(["-e", &script])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
        #[cfg(target_os = "linux")]
        {
            let ok = Command::new("wmctrl")
                .args(["-a", "GX 470"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_ok();
            if !ok {
                let _ = Command::new("xdotool")
                    .args(["search", "--name", "GX 470", "windowactivate"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }
        }
        debug!("requested focus return to GX 470 UI window after Google sign-in");
    }

    /// Stops any managed browser child and removes the saved Chromium profile if safe.
    pub fn clear_saved_profile(&self) -> Result<(), String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "Auth manager lock poisoned".to_string())?;
        if let Some(mut child) = inner.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let dir = &inner.cfg.profile_dir;
        let is_safe = dir.file_name().and_then(|s| s.to_str()) == Some("chromium-profile")
            || dir.to_string_lossy().contains("gx470")
            || dir.starts_with(std::env::temp_dir());
        if !is_safe {
            return Err("Refusing to remove non-GX470 profile directory".to_string());
        }
        if dir.exists() {
            std::fs::remove_dir_all(dir)
                .map_err(|err| format!("Failed to clear Chromium profile: {err}"))?;
        }
        Ok(())
    }
}
