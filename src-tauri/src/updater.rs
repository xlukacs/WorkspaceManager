//! In-app updates from GitHub releases.
//!
//! Checks run every 15 minutes in the background, downloading only happens on
//! request, and installing asks for a second confirmation. The renderer only
//! sees serialized [`UpdateState`] values and never touches the network or the
//! file system itself.

use semver::Version;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use url::Url;

const OWNER: &str = "xlukacs";
const REPO: &str = "WorkspaceManager";
const CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// Let the first window settle before the first check.
const STARTUP_DELAY: Duration = Duration::from_secs(20);
const PROGRESS_REPORT_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    version: String,
    tag_name: String,
    name: String,
    notes: String,
    release_url: String,
    published_at: Option<String>,
    asset_name: Option<String>,
    asset_size: Option<u64>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateState {
    status: String,
    current_version: String,
    info: Option<UpdateInfo>,
    progress: Option<f64>,
    error: Option<String>,
    last_checked_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
struct ReleaseAsset {
    name: String,
    url: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Clone, Debug)]
struct Release {
    version: String,
    tag_name: String,
    name: String,
    notes: String,
    release_url: String,
    published_at: Option<String>,
    assets: Vec<ReleaseAsset>,
}

pub struct Updater {
    app: AppHandle,
    current_version: String,
    state: Mutex<UpdateState>,
    asset: Mutex<Option<ReleaseAsset>>,
    downloaded_path: Mutex<Option<PathBuf>>,
    etag: Mutex<Option<String>>,
    check_lock: tokio::sync::Mutex<()>,
    action_lock: tokio::sync::Mutex<()>,
    client: reqwest::Client,
    updates_dir: PathBuf,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as u64).unwrap_or(0)
}

fn is_downloading_or_installing(status: &str) -> bool {
    matches!(status, "downloading" | "installing")
}

fn is_trusted_url(url: &Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    url.host_str().map(|host| {
        let host = host.to_lowercase();
        host == "github.com" || host.ends_with(".github.com") || host.ends_with(".githubusercontent.com")
    }).unwrap_or(false)
}

fn is_trusted_url_str(url: &str) -> bool {
    Url::parse(url).map(|url| is_trusted_url(&url)).unwrap_or(false)
}

/// Accepts `v1.2`, `1.2.3` and prereleases such as `v1.2.3-beta.1`.
fn parse_tag_version(tag: &str) -> Option<Version> {
    let trimmed = tag.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let mut parts = without_build.splitn(2, '-');
    let numbers = parts.next().unwrap_or_default();
    let prerelease = parts.next();
    let padded = match numbers.split('.').count() {
        1 => format!("{numbers}.0.0"),
        2 => format!("{numbers}.0"),
        _ => numbers.to_string(),
    };
    let candidate = match prerelease {
        Some(prerelease) => format!("{padded}-{prerelease}"),
        None => padded,
    };
    Version::parse(&candidate).ok()
}

/// A tag that is not a version can never be shown to be newer.
fn is_newer_version(candidate: &str, current: &str) -> bool {
    match (parse_tag_version(candidate), parse_tag_version(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

fn parse_asset(value: &Value) -> Option<ReleaseAsset> {
    let name = value.get("name")?.as_str()?.to_string();
    let url = value.get("browser_download_url")?.as_str()?.to_string();
    if !is_trusted_url_str(&url) {
        return None;
    }
    Some(ReleaseAsset {
        name,
        url,
        size: value.get("size").and_then(Value::as_u64).unwrap_or(0),
        digest: value
            .get("digest")
            .and_then(Value::as_str)
            .filter(|digest| digest.starts_with("sha256:"))
            .map(str::to_string),
    })
}

fn parse_release(value: &Value) -> Option<Release> {
    if value.get("draft").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let tag_name = value.get("tag_name")?.as_str()?.trim().to_string();
    if tag_name.is_empty() {
        return None;
    }
    let version = tag_name.trim_start_matches(['v', 'V']).to_string();
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .map(|assets| assets.iter().filter_map(parse_asset).collect())
        .unwrap_or_default();
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&tag_name)
        .to_string();

    Some(Release {
        version,
        tag_name,
        name,
        notes: value.get("body").and_then(Value::as_str).unwrap_or_default().to_string(),
        release_url: value
            .get("html_url")
            .and_then(Value::as_str)
            .filter(|url| is_trusted_url_str(url))
            .map(str::to_string)
            .unwrap_or_else(|| format!("https://github.com/{OWNER}/{REPO}/releases")),
        published_at: value.get("published_at").and_then(Value::as_str).map(str::to_string),
        assets,
    })
}

const ARCH_PATTERNS: &[(&str, &str)] = &[
    ("x86_64", "x64"),
    ("amd64", "x64"),
    ("x64", "x64"),
    ("aarch64", "arm64"),
    ("arm64", "arm64"),
    ("ia32", "ia32"),
    ("i386", "ia32"),
    ("x86", "ia32"),
];

fn normalized_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

fn detected_arch(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    // Most specific token first, so x86_64 is not mistaken for 32-bit x86.
    ARCH_PATTERNS.iter().find(|(token, _)| lower.contains(token)).map(|(_, arch)| *arch)
}

fn pick_asset(assets: &[ReleaseAsset], arch: &str, predicate: impl Fn(&str) -> bool) -> Option<ReleaseAsset> {
    let matching: Vec<&ReleaseAsset> = assets.iter().filter(|asset| predicate(&asset.name.to_lowercase())).collect();
    matching
        .iter()
        .find(|asset| detected_arch(&asset.name) == Some(arch))
        // An asset with no architecture token is the only safe fallback:
        // never install an artifact explicitly built for another architecture.
        .or_else(|| matching.iter().find(|asset| detected_arch(&asset.name).is_none()))
        .map(|asset| (*asset).clone())
}

/// Picks the installable artifact for this platform: the NSIS setup before the
/// portable exe on Windows, and the `.deb` on Linux.
fn select_update_asset(assets: &[ReleaseAsset], os: &str, arch: &str) -> Option<ReleaseAsset> {
    let installable: Vec<ReleaseAsset> = assets
        .iter()
        .filter(|asset| {
            let name = asset.name.to_lowercase();
            !(name.ends_with(".blockmap") || name.ends_with(".yml") || name.ends_with(".json") || name.ends_with(".sha256"))
        })
        .cloned()
        .collect();

    match os {
        "windows" => pick_asset(&installable, arch, |name| name.ends_with(".exe") && name.contains("setup"))
            .or_else(|| pick_asset(&installable, arch, |name| name.ends_with(".exe"))),
        "linux" => pick_asset(&installable, arch, |name| name.ends_with(".deb"))
            .or_else(|| pick_asset(&installable, arch, |name| name.ends_with(".appimage"))),
        "macos" => pick_asset(&installable, arch, |name| name.ends_with(".dmg"))
            .or_else(|| pick_asset(&installable, arch, |name| name.ends_with(".zip"))),
        _ => None,
    }
}

fn safe_file_name(name: &str) -> String {
    // Split on both separators so a Windows-style asset name is safe on Linux too.
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    if base.is_empty() || base == "." || base == ".." {
        return "update.pkg".to_string();
    }
    base.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | ' ') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn to_update_info(release: &Release, asset: Option<&ReleaseAsset>) -> UpdateInfo {
    UpdateInfo {
        version: release.version.clone(),
        tag_name: release.tag_name.clone(),
        name: release.name.clone(),
        notes: release.notes.clone(),
        release_url: release.release_url.clone(),
        published_at: release.published_at.clone(),
        asset_name: asset.map(|asset| asset.name.clone()),
        asset_size: asset.map(|asset| asset.size),
    }
}

impl Updater {
    pub fn new(app: &AppHandle) -> Self {
        let current_version = app.package_info().version.to_string();
        let updates_dir = app
            .path()
            .app_data_dir()
            .unwrap_or_else(|_| std::env::temp_dir().join("workspace-manager"))
            .join("updates");
        let client = reqwest::Client::builder()
            .user_agent(format!("WorkspaceManager/{current_version}"))
            .connect_timeout(Duration::from_secs(15))
            // Per-read timeout: a stalled connection fails instead of holding the lock forever.
            .read_timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    attempt.error("too many redirects")
                } else if is_trusted_url(attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            app: app.clone(),
            state: Mutex::new(UpdateState {
                status: "idle".to_string(),
                current_version: current_version.clone(),
                info: None,
                progress: None,
                error: None,
                last_checked_at: None,
            }),
            current_version,
            asset: Mutex::new(None),
            downloaded_path: Mutex::new(None),
            etag: Mutex::new(None),
            check_lock: tokio::sync::Mutex::new(()),
            action_lock: tokio::sync::Mutex::new(()),
            client,
            updates_dir,
        }
    }

    /// Starts the 15-minute background check. Call once from setup.
    pub fn start(self: &Arc<Self>) {
        let updater = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(STARTUP_DELAY).await;
            loop {
                updater.check().await;
                tokio::time::sleep(CHECK_INTERVAL).await;
            }
        });
    }

    pub fn snapshot(&self) -> UpdateState {
        self.state.lock().expect("update state poisoned").clone()
    }

    fn patch(&self, update: impl FnOnce(&mut UpdateState)) {
        let snapshot = {
            let mut state = self.state.lock().expect("update state poisoned");
            update(&mut state);
            state.clone()
        };
        let _ = self.app.emit("updates:state", snapshot);
    }

    fn patch_failure(&self, message: String) {
        // Runs while the action lock is held, so this is the state no one else can change.
        let current = self.snapshot();
        let status = if current.info.is_some() { current.status } else { "error".to_string() };
        self.patch(|state| {
            state.status = status;
            state.error = Some(message);
            state.last_checked_at = Some(now_ms());
        });
    }

    pub async fn check(&self) -> UpdateState {
        let _guard = self.check_lock.lock().await;
        if is_downloading_or_installing(&self.snapshot().status) {
            return self.snapshot();
        }
        let previous = self.snapshot();
        if previous.info.is_some() {
            // Keep the notice on screen while re-checking.
            self.patch(|state| state.error = None);
        } else {
            self.patch(|state| {
                state.status = "checking".to_string();
                state.error = None;
            });
        }

        let mut request = self
            .client
            .get(format!("https://api.github.com/repos/{OWNER}/{REPO}/releases/latest"))
            .header("Accept", "application/vnd.github+json");
        if let Some(etag) = self.etag.lock().expect("etag poisoned").clone() {
            request = request.header("If-None-Match", etag);
        }

        let response = request.send().await;
        // Serialize state changes with downloads and installs, and re-check
        // under the lock: a check resolving late must not overwrite them.
        let _action = self.action_lock.lock().await;
        if is_downloading_or_installing(&self.snapshot().status) {
            return self.snapshot();
        }

        match response {
            Err(error) => self.patch_failure(format!("Could not reach GitHub: {error}")),
            Ok(response) => {
                let status = response.status();
                let etag = response.headers().get("etag").and_then(|value| value.to_str().ok()).map(str::to_string);
                if status.as_u16() == 304 {
                    // Nothing changed on GitHub: restore whatever is on screen now.
                    let restored = if self.snapshot().info.is_some() { self.snapshot().status } else { "up-to-date".to_string() };
                    self.patch(|state| {
                        state.status = restored;
                        state.last_checked_at = Some(now_ms());
                    });
                } else if status.as_u16() == 404 {
                    *self.asset.lock().expect("asset poisoned") = None;
                    if self.snapshot().status == "downloaded" {
                        // The installer is already here; a deleted release must not hide it.
                        self.patch(|state| state.last_checked_at = Some(now_ms()));
                    } else {
                        self.patch(|state| {
                            state.status = "up-to-date".to_string();
                            state.info = None;
                            state.progress = None;
                            state.last_checked_at = Some(now_ms());
                        });
                    }
                } else if !status.is_success() {
                    self.patch_failure(format!("GitHub returned {status}"));
                } else {
                    match response.json::<Value>().await {
                        Ok(payload) => {
                            // Store the ETag only once the body parsed; otherwise the
                            // next check gets 304 forever and never retries.
                            if self.apply_release(&payload) {
                                if let Some(etag) = etag {
                                    *self.etag.lock().expect("etag poisoned") = Some(etag);
                                }
                            }
                        }
                        Err(error) => self.patch_failure(format!("Could not read the release: {error}")),
                    }
                }
            }
        }

        self.snapshot()
    }

    /// Returns true when the payload was a readable release (even if not newer).
    fn apply_release(&self, payload: &Value) -> bool {
        if is_downloading_or_installing(&self.snapshot().status) {
            return false;
        }
        let Some(release) = parse_release(payload) else {
            self.patch(|state| {
                state.status = "error".to_string();
                state.error = Some("The latest GitHub release could not be read.".to_string());
                state.last_checked_at = Some(now_ms());
            });
            return false;
        };
        let asset = select_update_asset(&release.assets, std::env::consts::OS, normalized_arch());
        let info = to_update_info(&release, asset.as_ref());
        let last_checked_at = Some(now_ms());

        if !is_newer_version(&release.version, &self.current_version) {
            *self.asset.lock().expect("asset poisoned") = None;
            self.patch(|state| {
                state.status = "up-to-date".to_string();
                state.info = None;
                state.progress = None;
                state.last_checked_at = last_checked_at;
            });
            return true;
        }

        let Some(asset) = asset else {
            *self.asset.lock().expect("asset poisoned") = None;
            self.patch(|state| {
                state.status = "available".to_string();
                state.info = Some(info);
                state.progress = None;
                state.last_checked_at = last_checked_at;
                state.error = Some("No installer for this platform was attached to the release.".to_string());
            });
            return true;
        };

        // A later check must not throw away an update that is already downloaded.
        let already_downloaded = self.snapshot().info.as_ref().map(|current| current.version == info.version).unwrap_or(false)
            && self.snapshot().status == "downloaded";
        if already_downloaded {
            self.patch(|state| {
                state.info = Some(info);
                state.last_checked_at = last_checked_at;
            });
            return true;
        }

        *self.asset.lock().expect("asset poisoned") = Some(asset);
        *self.downloaded_path.lock().expect("download path poisoned") = None;
        self.patch(|state| {
            state.status = "available".to_string();
            state.info = Some(info);
            state.progress = None;
            state.last_checked_at = last_checked_at;
            state.error = None;
        });
        true
    }

    pub async fn download(&self) -> Result<UpdateState, String> {
        let _guard = self.action_lock.lock().await;
        let status = self.snapshot().status;
        if status == "downloaded" || status == "installing" {
            return Ok(self.snapshot());
        }
        if status != "available" {
            return Err("There is no update to download.".to_string());
        }
        let asset = self
            .asset
            .lock()
            .expect("asset poisoned")
            .clone()
            .ok_or_else(|| "There is no update to download.".to_string())?;
        if asset.digest.is_none() {
            let message = "This release does not publish a checksum, so the update was not downloaded.".to_string();
            self.patch(|state| state.error = Some(message.clone()));
            return Err(message);
        }

        std::fs::create_dir_all(&self.updates_dir).map_err(|error| format!("Could not create the update folder: {error}"))?;
        let target = self.updates_dir.join(safe_file_name(&asset.name));
        let _ = std::fs::remove_file(&target);
        self.patch(|state| {
            state.status = "downloading".to_string();
            state.progress = Some(0.0);
            state.error = None;
        });

        match self.download_to(&asset, &target).await {
            Ok(()) => {
                *self.downloaded_path.lock().expect("download path poisoned") = Some(target);
                self.patch(|state| {
                    state.status = "downloaded".to_string();
                    state.progress = Some(1.0);
                    state.error = None;
                });
            }
            Err(error) => {
                let _ = std::fs::remove_file(&target);
                self.patch(|state| {
                    state.status = "available".to_string();
                    state.progress = None;
                    state.error = Some(error);
                });
            }
        }

        Ok(self.snapshot())
    }

    async fn download_to(&self, asset: &ReleaseAsset, target: &Path) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;

        let mut response = self
            .client
            .get(&asset.url)
            .send()
            .await
            .map_err(|error| format!("The update download failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("The update download failed ({}).", response.status()));
        }

        let total = response.content_length().unwrap_or(asset.size);
        let mut file = tokio::fs::File::create(target)
            .await
            .map_err(|error| format!("Could not save the update: {error}"))?;
        let mut hasher = Sha256::new();
        let mut received: u64 = 0;
        let mut last_report = Instant::now();

        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("The update download was interrupted: {error}"))?
        {
            file.write_all(&chunk)
                .await
                .map_err(|error| format!("Could not save the update: {error}"))?;
            hasher.update(&chunk);
            received += chunk.len() as u64;
            if last_report.elapsed() >= PROGRESS_REPORT_INTERVAL {
                last_report = Instant::now();
                let progress = if total > 0 { Some((received as f64 / total as f64).min(1.0)) } else { None };
                self.patch(|state| state.progress = progress);
            }
        }
        file.flush().await.map_err(|error| format!("Could not save the update: {error}"))?;

        if asset.size > 0 && received != asset.size {
            return Err(format!("The update download was incomplete ({received} of {} bytes).", asset.size));
        }
        if let Some(digest) = &asset.digest {
            let actual = format!("{:x}", hasher.finalize());
            let expected = digest.strip_prefix("sha256:").unwrap_or(digest).to_lowercase();
            if actual != expected {
                return Err("The downloaded update failed its checksum and was discarded.".to_string());
            }
        }
        Ok(())
    }

    pub async fn install(&self) -> Result<Value, String> {
        let _guard = self.action_lock.lock().await;
        let status = self.snapshot().status;
        if status != "downloaded" {
            return Err("No downloaded update is ready to install.".to_string());
        }
        let path = self
            .downloaded_path
            .lock()
            .expect("download path poisoned")
            .clone()
            .ok_or_else(|| "No downloaded update is ready to install.".to_string())?;
        let version = self.snapshot().info.map(|info| info.version).unwrap_or_default();

        if !self.confirm_install(&version).await {
            return Ok(json!({ "action": "cancelled", "message": "" }));
        }
        self.patch(|state| state.status = "installing".to_string());

        match open::that(&path) {
            Ok(()) if cfg!(target_os = "windows") => {
                let app = self.app.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    app.exit(0);
                });
                Ok(json!({ "action": "restarting", "message": "Restarting to install the update…" }))
            }
            Ok(()) => {
                self.patch(|state| state.status = "downloaded".to_string());
                Ok(json!({
                    "action": "installer-opened",
                    "message": "Opened the installer. Finish installing, then reopen Workspace Manager."
                }))
            }
            Err(error) => {
                self.patch(|state| {
                    state.status = "downloaded".to_string();
                    state.error = Some(format!("Could not start the installer: {error}"));
                });
                Err(format!("Could not start the installer: {error}"))
            }
        }
    }

    /// The second confirmation, shown before anything is installed or restarted.
    async fn confirm_install(&self, version: &str) -> bool {
        let app = self.app.clone();
        let version = version.to_string();
        let windows = cfg!(target_os = "windows");
        tauri::async_runtime::spawn_blocking(move || {
            let message = if windows {
                format!("Restart Workspace Manager to install {version}?")
            } else {
                format!("Open the installer for {version}?")
            };
            app.dialog()
                .message(message)
                .title("Install update")
                .kind(MessageDialogKind::Info)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    if windows { "Restart and install".to_string() } else { "Open installer".to_string() },
                    "Cancel".to_string(),
                ))
                .blocking_show()
        })
        .await
        .unwrap_or(false)
    }

    /// Called by the single `ipc` command for every `updates.*` channel.
    pub async fn dispatch(&self, channel: &str, _args: &[Value]) -> Result<Value, String> {
        let state = match channel {
            "updates.getState" => self.snapshot(),
            "updates.check" => self.check().await,
            "updates.download" => self.download().await?,
            "updates.install" => return self.install().await,
            other => return Err(format!("Unknown channel: {other}")),
        };
        serde_json::to_value(state).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> ReleaseAsset {
        ReleaseAsset {
            name: name.to_string(),
            url: format!("https://github.com/xlukacs/WorkspaceManager/releases/download/v1.2.0/{name}"),
            size: 1024,
            digest: None,
        }
    }

    fn release_payload() -> Value {
        json!({
            "tag_name": "v1.2.0",
            "name": "Workspace Manager 1.2.0",
            "body": "Fixes",
            "html_url": "https://github.com/xlukacs/WorkspaceManager/releases/tag/v1.2.0",
            "published_at": "2026-01-02T03:04:05Z",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "Workspace Manager-1.2.0-setup-x64.exe",
                    "browser_download_url": "https://github.com/xlukacs/WorkspaceManager/releases/download/v1.2.0/setup.exe",
                    "size": 120,
                    "digest": "sha256:abc123"
                },
                { "name": "untrusted", "browser_download_url": "https://evil.example/payload.exe", "size": 1 },
                { "name": "no url" }
            ]
        })
    }

    #[test]
    fn compares_versions_and_prereleases() {
        assert!(is_newer_version("1.2.4", "1.2.3"));
        assert!(is_newer_version("v2.0.0", "1.99.99"));
        assert!(!is_newer_version("1.2.3", "1.2.3"));
        assert!(!is_newer_version("1.2.3-beta.1", "1.2.3"));
        assert!(!is_newer_version("nightly", "1.2.3"));
        assert!(is_newer_version("1.2.3", "1.2.3-beta.1"));
    }

    #[test]
    fn parses_a_release_and_drops_untrusted_assets() {
        let release = parse_release(&release_payload()).expect("release");
        assert_eq!(release.version, "1.2.0");
        assert_eq!(release.name, "Workspace Manager 1.2.0");
        assert_eq!(release.assets.len(), 1);
        assert_eq!(release.assets[0].digest.as_deref(), Some("sha256:abc123"));
    }

    #[test]
    fn ignores_drafts_and_missing_tags() {
        let payload = release_payload();
        let mut draft = payload.clone();
        draft["draft"] = json!(true);
        assert!(parse_release(&draft).is_none());
        let mut no_tag = payload;
        no_tag["tag_name"] = json!("");
        assert!(parse_release(&no_tag).is_none());
    }

    #[test]
    fn prefers_the_windows_setup_and_the_linux_deb() {
        let assets = vec![
            asset("Workspace Manager-1.2.0-portable-x64.exe"),
            asset("Workspace Manager-1.2.0-setup-x64.exe"),
            asset("Workspace Manager-1.2.0-x64.deb"),
            asset("latest.yml"),
            asset("Workspace Manager-1.2.0-setup-x64.exe.blockmap"),
        ];
        assert_eq!(select_update_asset(&assets, "windows", "x64").unwrap().name, "Workspace Manager-1.2.0-setup-x64.exe");
        assert_eq!(select_update_asset(&assets, "linux", "x64").unwrap().name, "Workspace Manager-1.2.0-x64.deb");
        assert!(select_update_asset(&[asset("source.tar.gz")], "windows", "x64").is_none());
    }

    #[test]
    fn matches_the_requested_architecture() {
        let assets = vec![asset("Workspace Manager-1.2.0-arm64.deb"), asset("Workspace Manager-1.2.0-x64.deb")];
        assert_eq!(select_update_asset(&assets, "linux", "arm64").unwrap().name, "Workspace Manager-1.2.0-arm64.deb");
        assert_eq!(select_update_asset(&assets, "linux", "x64").unwrap().name, "Workspace Manager-1.2.0-x64.deb");
        // Never fall back to an installer explicitly built for another architecture.
        assert!(select_update_asset(&[asset("Workspace Manager-1.2.0-arm64.deb")], "linux", "x64").is_none());
        // An unlabeled asset is still a safe fallback.
        assert!(select_update_asset(&[asset("workspace-manager.deb")], "linux", "x64").is_some());
    }

    #[test]
    fn rejects_untrusted_download_hosts() {
        assert!(is_trusted_url_str("https://github.com/xlukacs/WorkspaceManager/releases/download/v1/x.deb"));
        assert!(is_trusted_url_str("https://objects.githubusercontent.com/thing"));
        assert!(!is_trusted_url_str("http://github.com/x"));
        assert!(!is_trusted_url_str("https://github.com.evil.example/x"));
        assert!(!is_trusted_url_str("https://evil.example/x"));
        // WHATWG URL parsing treats the backslash as a path separator, so the real host is evil.example.
        assert!(!is_trusted_url_str("https://evil.example\\@github.com/x"));
    }

    #[test]
    fn keeps_asset_names_inside_the_update_folder() {
        assert_eq!(safe_file_name("../../evil.deb"), "evil.deb");
        assert_eq!(safe_file_name("..\\..\\evil.deb"), "evil.deb");
        assert_eq!(safe_file_name(".."), "update.pkg");
        assert_eq!(safe_file_name("Workspace Manager-1.2.0-x64.deb"), "Workspace Manager-1.2.0-x64.deb");
    }

    #[test]
    fn falls_back_to_the_releases_page_for_untrusted_html_urls() {
        let mut payload = release_payload();
        payload["html_url"] = json!("file:///etc/passwd");
        let release = parse_release(&payload).expect("release");
        assert_eq!(release.release_url, format!("https://github.com/{OWNER}/{REPO}/releases"));
    }
}
