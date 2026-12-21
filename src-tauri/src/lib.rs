//! Phases 3a-6: run the REAL OpenCode binary on-device, from inside this
//! Tauri/Rust app, in an isolated proot-style Linux userspace.
//! Phase 4 adds real chat: the composer sends to `opencode run` headlessly
//! inside the same provisioned rootfs (free models inside OpenCode itself;
//! no keys, no accounts, no client impersonation). The phase 3a fixed
//! probe is unchanged; 3b stabilized signing, preserved the provisioned
//! rootfs across app updates, and fixed the dark safe-area UI. Phase 6
//! separates chat/tools/probe/settings screens and replaces the one-shot
//! command panel with a TRUE persistent guest shell session.
//!
//! Bundled proot (in the APK as native libraries; see THIRD_PARTY.md and
//! the Android workflow) runs a pinned Ubuntu Base rootfs extracted into
//! app-private storage, with the pinned official OpenCode 2.4.3
//! linux-arm64 binary inside it. A fixed, non-interactive probe
//! (uname/id/opencode --version/opencode --help) proves it runs and its
//! real output goes to the chat screen.
//!
//! Phase 6 terminal: ONE persistent guest `/bin/sh` is spawned lazily
//! inside the same proot rootfs (clean env + DNS repair) and user lines
//! go only to its stdin. A unique sentinel printed after each line
//! reports `$?`; cd/env therefore persist in-session. This replaces the
//! phase-5 one-shot command panel (no relabeled one-shot is shipped).
//!
//! NOT here: file editing/manager, MCP/plugins, accounts/keys, and any
//! root/su/KernelSU. Downloads are SHA-256 verified before anything is
//! unpacked or executed.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

// Pinned official artifacts (see THIRD_PARTY.md for provenance/licenses).
const UBUNTU_VERSION: &str = "24.04.5";
const UBUNTU_URL: &str =
    "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ubuntu-base-24.04.5-base-arm64.tar.gz";
const UBUNTU_SHA256: &str =
    "a91d5a93010193712d346d761372b7c9db6dfcf093893161c64ca107f05914f2";
const OPENCODE_VERSION: &str = "2.4.3";
const OPENCODE_URL: &str =
    "https://registry.npmjs.org/@opencode/cli-linux-arm64/-/cli-linux-arm64-2.4.3.tgz";
const OPENCODE_SHA256: &str =
    "b6310e052c3403902f637f4a56890afe4e7d570fe131f153b198006d711741a3";
const OPENCODE_MEMBER: &str = "package/bin/opencode";

/// Provisioning-complete marker content. Keyed ONLY to the content pins
/// (Ubuntu Base version + OpenCode version above) — deliberately NOT to
/// the app versionName/versionCode (or any other app build metadata), so
/// a UI-only over-install (e.g. 0.3.0 -> 0.3.1) reuses the already
/// downloaded, checksum-verified rootfs instead of re-downloading
/// Ubuntu+OpenCode. Bump this only when the pinned contents change.
fn provisioning_marker_content() -> String {
    format!("ubuntu={UBUNTU_VERSION}\nopencode={OPENCODE_VERSION}\n")
}

fn marker_content_matches(content: &str) -> bool {
    content.trim() == provisioning_marker_content().trim()
}

const PROGRESS_EVENT: &str = "setup://progress";
// Bounded probe: a hung guest must not hang the app forever.
const PROBE_TIMEOUT: Duration = Duration::from_secs(180);
const CHAT_TIMEOUT: Duration = Duration::from_secs(180);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(180);
/// Persistent terminal: cap what is captured for one command (the
/// reader keeps draining past the cap so the guest never blocks on a
/// full pipe), cap the user's command text, and cap what is shown.
const COMMAND_CAPTURE_MAX_BYTES: usize = 1024 * 1024;
const COMMAND_MAX_CHARS: usize = 4000;
const COMMAND_OUTPUT_MAX_CHARS: usize = 12000;
const TERMINAL_RESTART_MESSAGE: &str = "أُعيد تشغيل جلسة الطرفية من /root.";
// Downloads: allow slow connections, but not an endless trickle.
const DOWNLOAD_BUDGET: Duration = Duration::from_secs(30 * 60);

#[derive(Serialize)]
pub struct ProbeStatus {
    installed: bool,
    detail: String,
}

#[derive(Serialize, Clone)]
pub struct ChatReply {
    text: String,
    activities: Vec<ChatActivity>,
}

/// One honest activity step parsed from the real OpenCode NDJSON
/// stream (thinking step, tool invocation, or provider retry). The UI
/// never invents thinking text: this is only filled from real events.
#[derive(Serialize, Clone, Debug)]
pub struct ChatActivity {
    kind: String,
    label: String,
    detail: String,
    duration_ms: Option<u64>,
}

#[derive(Serialize)]
pub struct SettingsSnapshot {
    installed: bool,
    detail: String,
    ubuntu_version: String,
    opencode_version: String,
    app_version: String,
    rootfs_bytes: u64,
    opencode_bytes: u64,
    cache_bytes: u64,
    package_count: usize,
    last_error: String,
    policy_mode: String,
    text_size: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct AppSettings {
    policy_mode: String,
    text_size: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            policy_mode: "sensitive".to_string(),
            text_size: "normal".to_string(),
        }
    }
}

/// Parsed `opencode run --format json` NDJSON output.
struct ParsedChat {
    text: String,
    session_id: Option<String>,
    error: Option<String>,
    last_retry: Option<String>,
    activities: Vec<ChatActivity>,
}

struct Paths {
    rootfs: PathBuf,
    cache_dir: PathBuf,
    ubuntu_tar: PathBuf,
    opencode_tgz: PathBuf,
    marker: PathBuf,
    chat_session: PathBuf,
    settings_file: PathBuf,
    last_error_file: PathBuf,
    proot_tmp: PathBuf,
    native_dir: PathBuf,
}

impl Paths {
    fn opencode_bin(&self) -> PathBuf {
        self.rootfs.join("usr/local/bin/opencode")
    }

    fn is_installed(&self) -> bool {
        // symlink_metadata for bin/sh: it may be a guest-absolute symlink
        // that must not be resolved against the Android host filesystem.
        // The marker must match the CURRENT content pins exactly: an
        // older marker means older contents, so setup re-runs (and
        // re-downloads) only for a content change, never for an app update.
        self.marker.is_file()
            && fs::read_to_string(&self.marker)
                .map(|c| marker_content_matches(&c))
                .unwrap_or(false)
            && self.opencode_bin().is_file()
            && fs::symlink_metadata(self.rootfs.join("bin/sh")).is_ok()
    }
}

fn progress(app: &AppHandle, line: String) {
    let _ = app.emit(PROGRESS_EVENT, line);
}

/// Directory the system unpacked our native libraries into (Android
/// `applicationInfo.nativeLibraryDir`) — the one place an app may execute
/// bundled programs from. Found via /proc/self/maps: the loaded mapping
/// of our own library lives in exactly that directory.
fn native_library_dir() -> Option<PathBuf> {
    let maps = fs::read_to_string("/proc/self/maps").ok()?;
    let mut fallback: Option<PathBuf> = None;
    for line in maps.lines() {
        let mut parts = line.split_whitespace();
        let _ = parts.next();
        let _ = parts.next();
        let _ = parts.next();
        let _ = parts.next();
        let _ = parts.next();
        let Some(pathname) = parts.next() else { continue };
        if !pathname.starts_with('/') {
            continue;
        }
        if pathname.ends_with("/libopencode_rust_agent_lib.so") {
            if let Some(parent) = Path::new(pathname).parent() {
                return Some(parent.to_path_buf());
            }
        }
        if fallback.is_none()
            && pathname.contains("/lib/arm64/")
            && pathname.ends_with(".so")
        {
            if let Some(parent) = Path::new(pathname).parent() {
                fallback = Some(parent.to_path_buf());
            }
        }
    }
    fallback
}

fn collect_paths(app: &AppHandle) -> Result<Paths, String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("تعذّر فتح مجلد بيانات التطبيق: {e}"))?;
    let linux_home = base.join("linux");
    let native_dir = native_library_dir().ok_or_else(|| {
        "تعذّر العثور على مجلد المكتبات الأصلية داخل التطبيق.".to_string()
    })?;
    Ok(Paths {
        rootfs: linux_home.join("ubuntu"),
        cache_dir: linux_home.join("cache"),
        ubuntu_tar: linux_home.join("cache/ubuntu-base.tar.gz"),
        opencode_tgz: linux_home.join("cache/opencode.tgz"),
        marker: linux_home.join(".opencode-rust-ready"),
        chat_session: linux_home.join("chat-session.txt"),
        settings_file: linux_home.join("settings.json"),
        last_error_file: linux_home.join("last-error.txt"),
        proot_tmp: linux_home.join("proot-tmp"),
        native_dir,
    })
}

#[tauri::command]
fn probe_status(app: AppHandle) -> Result<ProbeStatus, String> {
    let paths = collect_paths(&app)?;
    let installed = paths.is_installed();
    Ok(ProbeStatus {
        installed,
        detail: if installed {
            "بيئة لينكس وOpenCode جاهزان داخل التطبيق — اضغط الزر لتشغيل الفحص."
                .to_string()
        } else {
            "البيئة غير مُعدّة بعد — أول تشغيل سينزّل Ubuntu وOpenCode ويتحقق من بصمتهما."
                .to_string()
        },
    })
}


fn valid_policy_mode(mode: &str) -> bool {
    matches!(mode, "always" | "sensitive" | "direct")
}

fn valid_text_size(size: &str) -> bool {
    matches!(size, "normal" | "large")
}

fn load_app_settings(paths: &Paths) -> AppSettings {
    let mut settings = fs::read_to_string(&paths.settings_file)
        .ok()
        .and_then(|text| serde_json::from_str::<AppSettings>(&text).ok())
        .unwrap_or_default();
    if !valid_policy_mode(&settings.policy_mode) {
        settings.policy_mode = "sensitive".to_string();
    }
    if !valid_text_size(&settings.text_size) {
        settings.text_size = "normal".to_string();
    }
    settings
}

fn save_app_settings(paths: &Paths, settings: &AppSettings) -> Result<(), String> {
    if let Some(parent) = paths.settings_file.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("تعذّر إنشاء مجلد حفظ الإعدادات: {e}"))?;
    }
    let text = serde_json::to_string(settings)
        .map_err(|e| format!("تعذّر تجهيز الإعدادات للحفظ: {e}"))?;
    fs::write(&paths.settings_file, text)
        .map_err(|e| format!("تعذّر حفظ الإعدادات داخل التطبيق: {e}"))
}

fn remember_last_error(app: &AppHandle, message: &str) {
    if let Ok(paths) = collect_paths(app) {
        if let Some(parent) = paths.last_error_file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&paths.last_error_file, message);
    }
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&current) else {
            continue;
        };
        let kind = meta.file_type();
        if kind.is_dir() {
            if let Ok(entries) = fs::read_dir(&current) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        } else if kind.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn installed_package_count(rootfs: &Path) -> usize {
    let status = rootfs.join("var/lib/dpkg/status");
    fs::read_to_string(status)
        .map(|text| text.lines().filter(|line| line.starts_with("Package:")).count())
        .unwrap_or(0)
}

#[tauri::command]
fn settings_snapshot(app: AppHandle) -> Result<SettingsSnapshot, String> {
    let paths = collect_paths(&app)?;
    let installed = paths.is_installed();
    let settings = load_app_settings(&paths);
    let last_error = fs::read_to_string(&paths.last_error_file)
        .map(|text| text.trim().to_string())
        .unwrap_or_default();
    Ok(SettingsSnapshot {
        installed,
        detail: if installed {
            "بيئة لينكس وOpenCode جاهزان داخل التطبيق.".to_string()
        } else {
            "البيئة غير مُعدّة بعد — أكمل الإعداد مرة واحدة من شاشة فحص البيئة.".to_string()
        },
        ubuntu_version: UBUNTU_VERSION.to_string(),
        opencode_version: OPENCODE_VERSION.to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        rootfs_bytes: dir_size_bytes(&paths.rootfs),
        opencode_bytes: fs::metadata(paths.opencode_bin()).map(|m| m.len()).unwrap_or(0),
        cache_bytes: dir_size_bytes(&paths.cache_dir),
        package_count: installed_package_count(&paths.rootfs),
        last_error: if last_error.is_empty() {
            "لا أخطاء مسجّلة بعد.".to_string()
        } else {
            last_error
        },
        policy_mode: settings.policy_mode,
        text_size: settings.text_size,
    })
}

#[tauri::command]
fn save_settings(app: AppHandle, policy_mode: String, text_size: String) -> Result<String, String> {
    if !valid_policy_mode(&policy_mode) || !valid_text_size(&text_size) {
        return Err("قيمة إعدادات غير معروفة.".to_string());
    }
    let paths = collect_paths(&app)?;
    save_app_settings(
        &paths,
        &AppSettings {
            policy_mode,
            text_size,
        },
    )?;
    Ok("حُفظت الإعدادات داخل التطبيق.".to_string())
}

#[tauri::command]
fn reset_chat_session(app: AppHandle) -> Result<String, String> {
    let paths = collect_paths(&app)?;
    if paths.chat_session.exists() {
        fs::remove_file(&paths.chat_session)
            .map_err(|e| format!("تعذّر مسح جلسة المحادثة: {e}"))?;
    }
    Ok("تم مسح جلسة محادثة OpenCode. ستُنشأ جلسة جديدة عند الرسالة التالية.".to_string())
}

#[tauri::command]
fn open_app_permissions(app: AppHandle) -> Result<String, String> {
    let package = app.config().identifier.clone();
    let target = format!("package:{package}");
    let status = Command::new("/system/bin/am")
        .args([
            "start",
            "-a",
            "android.settings.APPLICATION_DETAILS_SETTINGS",
            "-d",
            &target,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("تعذّر فتح صفحة أذونات التطبيق في Android: {e}"))?;
    if status.success() {
        Ok("فُتحت صفحة أذونات التطبيق في إعدادات Android.".to_string())
    } else {
        Err("تعذّر فتح صفحة أذونات التطبيق من داخل التطبيق. افتحها يدوياً من إعدادات التطبيق في Android.".to_string())
    }
}

#[tauri::command]
async fn setup_and_probe(app: AppHandle) -> Result<String, String> {
    let error_app = app.clone();
    match tauri::async_runtime::spawn_blocking(move || setup_and_probe_blocking(&app)).await {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(e)) => {
            remember_last_error(&error_app, &e);
            Err(e)
        }
        Err(e) => {
            let message = format!("تعطّل عمل الإعداد في الخلفية: {e}");
            remember_last_error(&error_app, &message);
            Err(message)
        }
    }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|e| format!("تعذّر فتح الملف {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("تعذّرت قراءة الملف {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn download_verified(
    app: &AppHandle,
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    label: &str,
) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("تعذّر إنشاء مجلد التنزيل المؤقت: {e}"))?;
    }
    let tmp = dest.with_extension("part");
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(30))
        .timeout_read(Duration::from_secs(60))
        .build();
    progress(app, format!("تنزيل {label} من المصدر الرسمي..."));
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("فشل تنزيل {label}: {e}"))?;
    let total: Option<u64> = resp
        .header("content-length")
        .and_then(|v| v.parse::<u64>().ok());
    let mut reader = resp.into_reader();
    let mut file = fs::File::create(&tmp)
        .map_err(|e| format!("تعذّر إنشاء ملف التنزيل المؤقت: {e}"))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_mb: u64 = 0;
    let start = Instant::now();
    let mut buf = [0u8; 65536];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("توقّف تنزيل {label}: {e}"))?;
        if n == 0 {
            break;
        }
        if start.elapsed() > DOWNLOAD_BUDGET {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err(format!("انتهت مهلة تنزيل {label}."));
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("تعذّرت كتابة البيانات المنزّلة: {e}"))?;
        hasher.update(&buf[..n]);
        downloaded += n as u64;
        let mb = downloaded / (1024 * 1024);
        if mb > last_mb {
            last_mb = mb;
            match total {
                Some(t) if t > 0 => progress(
                    app,
                    format!(
                        "{label}: {mb} / {} ميغابايت ({}٪)",
                        t / (1024 * 1024),
                        downloaded * 100 / t
                    ),
                ),
                _ => progress(
                    app,
                    format!("{label}: {mb} ميغابايت تم تنزيلها حتى الآن"),
                ),
            }
        }
    }
    drop(file);
    let actual = format!("{:x}", hasher.finalize());
    if actual != expected_sha256 {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "بصمة {label} غير مطابقة بعد التنزيل، فلم يُستخدم الملف.\nالمتوقعة: {expected_sha256}\nالواصلة: {actual}"
        ));
    }
    fs::rename(&tmp, dest)
        .map_err(|e| format!("تعذّر حفظ الملف المنزّل: {e}"))?;
    progress(app, format!("{label}: اكتمل التنزيل وتحققت بصمة SHA-256."));
    Ok(())
}

fn ensure_downloaded(
    app: &AppHandle,
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    label: &str,
) -> Result<(), String> {
    if dest.is_file() {
        match sha256_file(dest) {
            Ok(actual) if actual == expected_sha256 => {
                progress(
                    app,
                    format!("{label}: موجود مسبقاً وبصمته صحيحة، لن يُعاد تنزيله."),
                );
                return Ok(());
            }
            Ok(_) => progress(
                app,
                format!("{label}: بصمة النسخة المخزّنة غير مطابقة، ستتم إعادة تنزيلها."),
            ),
            Err(e) => progress(
                app,
                format!("{label}: تعذّر التحقق من النسخة المخزّنة ({e})، ستتم إعادة تنزيلها."),
            ),
        }
    }
    download_verified(app, url, dest, expected_sha256, label)
}

fn safe_rel(path: &Path) -> Result<PathBuf, String> {
    let mut rel = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => rel.push(part),
            Component::CurDir => {}
            _ => {
                return Err(format!(
                    "مسار غير آمن داخل الأرشيف: {}",
                    path.display()
                ))
            }
        }
    }
    Ok(rel)
}

fn set_mode(path: &Path, mode: u32) {
    if mode != 0 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777));
    }
}

fn remove_existing(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(md) => {
            if md.is_dir() && !md.file_type().is_symlink() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
            .map_err(|e| format!("تعذّر استبدال عنصر قديم داخل الأرشيف: {e}"))
        }
        Err(_) => Ok(()),
    }
}

/// Extract a .tar.gz into `dest_root`, preserving permissions and
/// symlinks, without applying archive ownership (the app user owns the
/// files; proot fakes uid 0 inside the guest).
fn extract_tar_gz(archive: &Path, dest_root: &Path) -> Result<(), String> {
    let file = fs::File::open(archive)
        .map_err(|e| format!("تعذّر فتح الأرشيف: {e}"))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut ar = tar::Archive::new(gz);
    let entries =
        ar.entries().map_err(|e| format!("تعذّر قراءة الأرشيف: {e}"))?;
    for entry in entries {
        let mut entry =
            entry.map_err(|e| format!("تعذّر قراءة عنصر داخل الأرشيف: {e}"))?;
        let raw_path = entry
            .path()
            .map_err(|e| format!("مسار تالف داخل الأرشيف: {e}"))?;
        let rel = safe_rel(&raw_path)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let out = dest_root.join(&rel);
        let header = entry.header();
        let entry_type = header.entry_type();
        let mode = header.mode().unwrap_or(0);
        let link_name: Option<PathBuf> =
            header.link_name().ok().flatten().map(|c| c.into_owned());
        match entry_type {
            tar::EntryType::Directory => {
                fs::create_dir_all(&out).map_err(|e| {
                    format!("تعذّر إنشاء مجلد داخل بيئة لينكس: {e}")
                })?;
                set_mode(&out, mode);
            }
            tar::EntryType::Regular | tar::EntryType::GNUSparse => {
                if let Some(parent) = out.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        format!("تعذّر إنشاء مجلد داخل بيئة لينكس: {e}")
                    })?;
                }
                let mut f = fs::File::create(&out).map_err(|e| {
                    format!("تعذّر إنشاء ملف داخل بيئة لينكس: {e}")
                })?;
                std::io::copy(&mut entry, &mut f).map_err(|e| {
                    format!("تعذّرت كتابة ملف داخل بيئة لينكس: {e}")
                })?;
                drop(f);
                set_mode(&out, mode);
            }
            tar::EntryType::Symlink => {
                if let Some(parent) = out.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        format!("تعذّر إنشاء مجلد داخل بيئة لينكس: {e}")
                    })?;
                }
                remove_existing(&out)?;
                let target = link_name
                    .ok_or_else(|| "رابط رمزي داخل الأرشيف بلا هدف.".to_string())?;
                symlink(&target, &out).map_err(|e| {
                    format!("تعذّر إنشاء رابط رمزي داخل بيئة لينكس: {e}")
                })?;
            }
            tar::EntryType::Link => {
                if let Some(parent) = out.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        format!("تعذّر إنشاء مجلد داخل بيئة لينكس: {e}")
                    })?;
                }
                remove_existing(&out)?;
                let target = link_name
                    .ok_or_else(|| "رابط صلب داخل الأرشيف بلا هدف.".to_string())?;
                let target_rel = safe_rel(&target)?;
                let src = dest_root.join(&target_rel);
                if fs::hard_link(&src, &out).is_err() {
                    fs::copy(&src, &out).map_err(|e| {
                        format!("تعذّر نسخ ملف مرتبط داخل بيئة لينكس: {e}")
                    })?;
                }
                set_mode(&out, mode);
            }
            _ => {
                // Device nodes, fifos and other special entries are
                // skipped: proot binds the host /dev, /proc and /sys.
            }
        }
    }
    Ok(())
}

fn extract_opencode_member(tgz: &Path, dest: &Path) -> Result<(), String> {
    let file = fs::File::open(tgz)
        .map_err(|e| format!("تعذّر فتح أرشيف OpenCode: {e}"))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut ar = tar::Archive::new(gz);
    let entries = ar
        .entries()
        .map_err(|e| format!("تعذّر قراءة أرشيف OpenCode: {e}"))?;
    for entry in entries {
        let mut entry =
            entry.map_err(|e| format!("تعذّر قراءة عنصر في أرشيف OpenCode: {e}"))?;
        let raw_path = entry
            .path()
            .map_err(|e| format!("مسار تالف في أرشيف OpenCode: {e}"))?;
        let rel = safe_rel(&raw_path)?;
        if rel == Path::new(OPENCODE_MEMBER) {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    format!("تعذّر إنشاء مجلد تثبيت OpenCode: {e}")
                })?;
            }
            let tmp = dest.with_extension("part");
            let mut f = fs::File::create(&tmp).map_err(|e| {
                format!("تعذّر إنشاء ملف OpenCode المؤقت: {e}")
            })?;
            std::io::copy(&mut entry, &mut f).map_err(|e| {
                format!("تعذّرت كتابة ملف OpenCode: {e}")
            })?;
            drop(f);
            set_mode(&tmp, 0o755);
            fs::rename(&tmp, dest).map_err(|e| {
                format!("تعذّر تثبيت ملف OpenCode في مكانه: {e}")
            })?;
            return Ok(());
        }
    }
    Err(format!(
        "أرشيف OpenCode لم يحتوِ على الملف المتوقع {OPENCODE_MEMBER}."
    ))
}

/// Working guest DNS configuration. The ubuntu-base tarball ships an
/// EMPTY /etc/resolv.conf, so in-guest name resolution fails with
/// EAI_AGAIN and OpenCode retries the provider connection forever
/// without ever replying (proven off-device in slice 4b: empty file
/// reproduces the phone's endless "Can't reach opencode.ai ...
/// getaddrinfo EAI_AGAIN" retries; this content makes the same
/// invocation reply). Public resolvers only; no proxy, no keys.
const GUEST_RESOLV_CONF: &str = "nameserver 1.1.1.1\nnameserver 8.8.8.8\nnameserver 9.9.9.9\n";

/// Repair the guest /etc/resolv.conf host-side. Runs on every guest
/// command, so a rootfs provisioned by an older build (empty file from
/// the ubuntu-base tarball) is fixed in place on the first run of a
/// build that carries this fix -- no re-download, no re-provisioning.
/// A symlink is replaced by a regular file, never followed.
fn ensure_guest_resolv_conf(rootfs: &Path) -> Result<(), String> {
    let etc = rootfs.join("etc");
    fs::create_dir_all(&etc)
        .map_err(|e| format!("تعذّر إنشاء مجلد إعدادات الشبكة داخل بيئة لينكس: {e}"))?;
    let target = etc.join("resolv.conf");
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_file() {
            if let Ok(current) = fs::read_to_string(&target) {
                if current == GUEST_RESOLV_CONF {
                    return Ok(());
                }
            }
        }
        fs::remove_file(&target)
            .map_err(|e| format!("تعذّر إصلاح إعدادات DNS داخل بيئة لينكس: {e}"))?;
    }
    fs::write(&target, GUEST_RESOLV_CONF)
        .map_err(|e| format!("تعذّر إصلاح إعدادات DNS داخل بيئة لينكس: {e}"))
}

/// Build a proot command that execs `guest_argv` directly inside the guest
/// (no guest shell unless the argv itself is one). The host environment is
/// cleared; the guest sees only the fixed env below, exactly like the
/// phase-3a probe.
fn guest_command(paths: &Paths, guest_argv: &[String]) -> Result<Command, String> {
    let proot = paths.native_dir.join("libproot.so");
    let loader = paths.native_dir.join("libproot-loader.so");
    if !proot.is_file() {
        return Err(
            "ملفات proot المضمّنة في التطبيق مفقودة، فلا يمكن تشغيل بيئة لينكس."
                .to_string(),
        );
    }
    fs::create_dir_all(&paths.proot_tmp)
        .map_err(|e| format!("تعذّر إنشاء مجلد عمل proot: {e}"))?;
    fs::create_dir_all(paths.rootfs.join("tmp"))
        .map_err(|e| format!("تعذّر إنشاء مجلد tmp داخل بيئة لينكس: {e}"))?;
    fs::create_dir_all(paths.rootfs.join("root"))
        .map_err(|e| format!("تعذّر إنشاء مجلد العمل داخل بيئة لينكس: {e}"))?;
    ensure_guest_resolv_conf(&paths.rootfs)?;

    let rootfs_arg = format!("--rootfs={}", paths.rootfs.display());
    let shm_bind = format!("--bind={}:/dev/shm", paths.rootfs.join("tmp").display());

    let mut cmd = Command::new(&proot);
    cmd.args([
        "--root-id",
        "--kill-on-exit",
        "--link2symlink",
        "-L",
        "--sysvipc",
        &rootfs_arg,
        "--bind=/dev",
        "--bind=/proc",
        "--bind=/sys",
        &shm_bind,
        "--cwd=/root",
        "/usr/bin/env",
        "-i",
        "HOME=/root",
        "LANG=C.UTF-8",
        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "TERM=xterm-256color",
        "TMPDIR=/tmp",
    ]);
    cmd.args(guest_argv);
    cmd.env_clear()
        .env("PROOT_LOADER", &loader)
        .env("PROOT_TMP_DIR", &paths.proot_tmp)
        .env("LD_LIBRARY_PATH", &paths.native_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(cmd)
}

struct CapturedOutput {
    stdout: String,
    stderr: String,
    code: String,
    timed_out: bool,
    truncated: bool,
}

fn run_guest_capture(
    cmd: Command,
    stdin_data: Option<&[u8]>,
    timeout: Duration,
) -> Result<CapturedOutput, String> {
    // Probe/chat outputs are small and trusted; keep a generous cap so
    // the reader threads still drain (never deadlock on a full pipe).
    run_guest_capture_capped(cmd, stdin_data, timeout, 8 * 1024 * 1024)
}

/// Spawn the guest command, optionally feed it stdin bytes, capture
/// stdout/stderr on threads (each stream captured up to
/// `max_bytes_per_stream`; bytes past the cap are drained and dropped
/// so a noisy guest command cannot fill memory or block on a pipe),
/// and kill it after `timeout`.
fn run_guest_capture_capped(
    mut cmd: Command,
    stdin_data: Option<&[u8]>,
    timeout: Duration,
    max_bytes_per_stream: usize,
) -> Result<CapturedOutput, String> {
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("تعذّر تشغيل بيئة لينكس داخل التطبيق: {e}"))?;
    // Write stdin on its own thread so a large message cannot deadlock
    // against a guest that is slow to read.
    let stdin_thread = match (stdin_data, child.stdin.take()) {
        (Some(data), Some(mut stdin)) => {
            let owned = data.to_vec();
            Some(std::thread::spawn(move || {
                let _ = stdin.write_all(&owned);
            }))
        }
        _ => None,
    };
    let out_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "تعذّر التقاط مخرجات بيئة لينكس.".to_string())?;
    let err_pipe = child
        .stderr
        .take()
        .ok_or_else(|| "تعذّر التقاط مخرجات بيئة لينكس.".to_string())?;
    fn read_capped<R: Read>(mut pipe: R, max_bytes_per_stream: usize) -> (Vec<u8>, bool) {
        let mut v: Vec<u8> = Vec::new();
        let mut truncated = false;
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if v.len() < max_bytes_per_stream {
                        let room = max_bytes_per_stream - v.len();
                        let take = room.min(n);
                        v.extend_from_slice(&buf[..take]);
                        if take < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(_) => break,
            }
        }
        (v, truncated)
    };
    let out_thread =
        std::thread::spawn(move || read_capped(out_pipe, max_bytes_per_stream));
    let err_thread =
        std::thread::spawn(move || read_capped(err_pipe, max_bytes_per_stream));

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        match child
            .try_wait()
            .map_err(|e| format!("تعذّر انتظار نتيجة التشغيل: {e}"))?
        {
            Some(_) => break,
            None => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| format!("تعذّر قراءة كود الخروج: {e}"))?;
    if let Some(handle) = stdin_thread {
        let _ = handle.join();
    }
    let (out_bytes, out_trunc) = out_thread.join().unwrap_or_default();
    let (err_bytes, err_trunc) = err_thread.join().unwrap_or_default();
    Ok(CapturedOutput {
        stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
        truncated: out_trunc || err_trunc,
        code: status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string()),
        timed_out,
    })
}

/// Run the ONE fixed probe inside the guest: uname, id, then the real
/// OpenCode binary's --version and first --help lines. No user input,
/// no shell exposed to the UI, no root.
fn run_probe(paths: &Paths) -> Result<String, String> {
    let script = "echo '== uname =='; uname -m; id; \
                  echo '== opencode --version =='; /usr/local/bin/opencode --version; \
                  echo '== opencode --help =='; /usr/local/bin/opencode --help 2>&1 | head -n 8";
    let argv: Vec<String> = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        script.to_string(),
    ];
    let cmd = guest_command(paths, &argv)?;
    let cap = run_guest_capture(cmd, None, PROBE_TIMEOUT)?;

    let mut text = cap.stdout.clone();
    let err_text = cap.stderr.clone();
    if !err_text.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("[stderr]\n");
        text.push_str(&err_text);
    }
    if text.trim().is_empty() {
        text.push_str("(لا مخرجات من الفحص)");
    }
    text.push_str(&format!("\n[exit={}]", cap.code));
    if cap.timed_out {
        text.push_str("\n[انتهت مهلة الفحص وتم إيقافه]");
    }
    Ok(text)
}

/// Remove ANSI CSI/OSC escape sequences from captured guest output.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for nc in chars.by_ref() {
                        if ('@'..='~').contains(&nc) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    for nc in chars.by_ref() {
                        if nc == '\u{7}' {
                            break;
                        }
                        if nc == '\u{1b}' {
                            let _ = chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Last few lines of guest stderr, ANSI-free and length-capped, for the
/// user-facing error bubble.
fn stderr_tail(s: &str) -> String {
    let clean = strip_ansi(s);
    let lines: Vec<&str> = clean.lines().collect();
    let start = lines.len().saturating_sub(8);
    let joined = lines[start..].join("\n");
    let max_chars = 800;
    if joined.chars().count() > max_chars {
        let skip = joined.chars().count() - max_chars;
        joined.chars().skip(skip).collect()
    } else {
        joined
    }
}

/// FIRST meaningful lines of guest stderr, ANSI-free and
/// length-capped, for the user-facing error bubble. A crash's first
/// panic lines are diagnostic; the last line is often only a
/// crash-report URL, which is why the phone's 0.4.0 bubble was opaque.
fn stderr_head(s: &str) -> String {
    let clean = strip_ansi(s);
    let mut picked: Vec<&str> = Vec::new();
    let mut total = 0usize;
    for line in clean.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if picked.len() >= 8 || total + line.chars().count() > 800 {
            break;
        }
        total += line.chars().count() + 1;
        picked.push(line);
    }
    picked.join("\n")
}

fn extract_error_message(event: &serde_json::Value) -> String {
    let candidates = [
        event.pointer("/error/data/message"),
        event.pointer("/error/message"),
        event.pointer("/part/error/data/message"),
        event.pointer("/part/error/message"),
        event.pointer("/part/message"),
        event.get("message"),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Some(s) = candidate.as_str() {
            if !s.trim().is_empty() {
                return s.to_string();
            }
        }
    }
    let fallback = event
        .get("error")
        .cloned()
        .unwrap_or_else(|| event.clone());
    fallback.to_string().chars().take(400).collect()
}

/// Parse `opencode run --format json` NDJSON: concatenate text parts
/// (latest text per part id, in first-seen order), remember the session
/// id, capture the first error event if any, and collect honest activity
/// steps (thinking/tool/retry) from real events only.
fn parse_chat_output(stdout: &str) -> ParsedChat {
    let mut order: Vec<String> = Vec::new();
    let mut texts: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut session_id: Option<String> = None;
    let mut error: Option<String> = None;
    let mut last_retry: Option<String> = None;
    let mut activities: Vec<ChatActivity> = Vec::new();
    let mut open_step_start: Option<i64> = None;
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if session_id.is_none() {
            if let Some(s) = value.get("sessionID").and_then(|v| v.as_str()) {
                session_id = Some(s.to_string());
            }
        }
        let timestamp = value.get("timestamp").and_then(|v| v.as_i64());
        let event_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match event_type {
            "text" => {
                if let Some(part) = value.get("part") {
                    let id = part
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let text = part
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !texts.contains_key(&id) {
                        order.push(id.clone());
                    }
                    texts.insert(id, text);
                }
            }
            "error" => {
                if error.is_none() {
                    error = Some(extract_error_message(&value));
                }
            }
            "retry" => {
                // Provider-reachability retries, e.g. the DNS failure
                // "Can't reach opencode.ai ... getaddrinfo EAI_AGAIN".
                // Keep the latest one: on timeout it is the reason the
                // send never produced a reply. Consecutive retries are
                // coalesced into one activity row.
                let msg = extract_error_message(&value);
                if !msg.trim().is_empty() {
                    last_retry = Some(msg.clone());
                    if let Some(last) = activities.last_mut().filter(|a| a.kind == "retry") {
                        last.detail = msg;
                    } else if activities.len() < 24 {
                        activities.push(ChatActivity {
                            kind: "retry".to_string(),
                            label: "إعادة الاتصال".to_string(),
                            detail: msg,
                            duration_ms: None,
                        });
                    }
                }
            }
            "step_start" => {
                open_step_start = timestamp;
            }
            "step_finish" => {
                let duration_ms = match (open_step_start, timestamp) {
                    (Some(start), Some(end)) if end >= start => Some((end - start) as u64),
                    _ => None,
                };
                open_step_start = None;
                let reasoning = value
                    .pointer("/part/tokens/reasoning")
                    .and_then(|v| v.as_u64())
                    .or_else(|| value.pointer("/tokens/reasoning").and_then(|v| v.as_u64()));
                let detail = match reasoning {
                    Some(0) | None => String::new(),
                    Some(n) => format!("رموز التفكير: {n}"),
                };
                if activities.len() < 24 {
                    activities.push(ChatActivity {
                        kind: "thinking".to_string(),
                        label: "التفكير".to_string(),
                        detail,
                        duration_ms,
                    });
                }
            }
            other if other.contains("tool") => {
                let part = value.get("part");
                let name = part
                    .and_then(|part| part.get("tool").or_else(|| part.get("name")))
                    .or_else(|| value.get("tool").or_else(|| value.get("name")))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut detail_parts: Vec<String> = Vec::new();
                if let Some(status) = part.and_then(|part| part.pointer("/state/status"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    detail_parts.push(status.to_string());
                }
                if let Some(input) = part.and_then(|part| part.pointer("/state/input")) {
                    let rendered = input.to_string();
                    detail_parts.push(rendered.chars().take(400).collect());
                }
                if activities.len() < 24 {
                    activities.push(ChatActivity {
                        kind: "tool".to_string(),
                        label: if name.is_empty() {
                            "تشغيل أداة".to_string()
                        } else {
                            format!("تشغيل {name}")
                        },
                        detail: detail_parts.join(" · "),
                        duration_ms: None,
                    });
                }
            }
            _ => {}
        }
    }
    let mut text = String::new();
    for id in &order {
        if let Some(part_text) = texts.get(id) {
            text.push_str(part_text);
        }
    }
    ParsedChat {
        text,
        session_id,
        error,
        last_retry,
        activities,
    }
}

/// Session ids issued by OpenCode look like `ses_...`; anything else in
/// our persistence file is ignored rather than passed to the CLI.
fn valid_session_id(s: &str) -> bool {
    s.len() >= 12
        && s.starts_with("ses_")
        && s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Phase 4 chat: send one user message to the REAL OpenCode CLI, headlessly
/// inside the already-provisioned proot rootfs, and return its real reply.
///
/// Invocation (verified against the pinned binary's own `run --help` and
/// exercised on a desktop build of the same 2.4.3): `opencode run
/// --standalone --format json [--session <id>]` with the user text on
/// stdin. The guest process is exec'd directly by proot (no `/bin/sh -c`
/// anywhere), so the message text can never be shell-interpreted. No
/// `--auto`: in non-interactive mode permission prompts are denied by
/// default, keeping this slice chat-only (no file/shell tool execution).
/// No model is pinned: signed out, the CLI itself offers the free
/// `opencode/*` models and picks its default, so a free-model rotation
/// needs no app update. Session continuity: the session id from the JSON
/// events is persisted in app-private storage and passed back with
/// `--session`; the CLI creates that session if it no longer exists.
fn chat_send_blocking(app: &AppHandle, raw_text: &str) -> Result<ChatReply, String> {
    let text = raw_text.trim();
    if text.is_empty() {
        return Err("الرسالة فارغة.".to_string());
    }
    let paths = collect_paths(app)?;
    if !paths.is_installed() {
        return Err(
            "بيئة لينكس وOpenCode ليست جاهزة بعد في هذا التطبيق. افتح «الأدوات ← فحص البيئة» واضغط زر «إعداد لينكس وتشغيل فحص OpenCode» أولاً حتى يكتمل التجهيز، ثم أعد إرسال رسالتك."
                .to_string(),
        );
    }

    let mut argv: Vec<String> = vec![
        "/usr/local/bin/opencode".to_string(),
        "run".to_string(),
        "--standalone".to_string(),
        "--format".to_string(),
        "json".to_string(),
    ];
    if let Ok(saved) = fs::read_to_string(&paths.chat_session) {
        let id = saved.trim();
        if valid_session_id(id) {
            argv.push("--session".to_string());
            argv.push(id.to_string());
        }
    }

    let cmd = guest_command(&paths, &argv)?;
    let cap = run_guest_capture(cmd, Some(text.as_bytes()), CHAT_TIMEOUT)?;
    let parsed = parse_chat_output(&cap.stdout);

    if let Some(id) = &parsed.session_id {
        if valid_session_id(id) {
            let tmp = paths.chat_session.with_extension("tmp");
            if fs::write(&tmp, id).is_ok() {
                let _ = fs::rename(&tmp, &paths.chat_session);
            }
        }
    }

    let reply = strip_ansi(&parsed.text);
    let reply = reply.trim().to_string();
    // Diagnosable failure detail, in priority order: an explicit
    // error event; on timeout the latest provider-retry reason (the
    // DNS/network cause); otherwise the FIRST stderr lines (a crash's
    // first panic lines), never only an opaque tail URL.
    let head = stderr_head(&cap.stderr);
    let detail = parsed
        .error
        .clone()
        .filter(|e| !e.trim().is_empty())
        .or_else(|| {
            if cap.timed_out {
                parsed.last_retry.clone().filter(|e| !e.trim().is_empty())
            } else {
                None
            }
        })
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| {
            if head.trim().is_empty() {
                stderr_tail(&cap.stderr)
            } else {
                head
            }
        });
    let detail = if detail.trim().is_empty() {
        "(لا توجد تفاصيل إضافية من OpenCode)".to_string()
    } else {
        detail
    };

    if cap.timed_out {
        return Err(format!(
            "انتهت مهلة انتظار رد OpenCode بعد {} ثانية وتم إيقافه.\n{}",
            CHAT_TIMEOUT.as_secs(),
            detail
        ));
    }
    if parsed.error.is_some() || cap.code != "0" {
        return Err(format!(
            "تعذّر الحصول على رد من OpenCode (رمز الخروج {}).\n{}",
            cap.code, detail
        ));
    }
    if reply.is_empty() {
        return Err(format!("لم يصل رد نصي من OpenCode.\n{}", detail));
    }
    Ok(ChatReply {
        text: reply,
        activities: parsed.activities,
    })
}

#[tauri::command]
async fn chat_send(app: AppHandle, text: String) -> Result<ChatReply, String> {
    let error_app = app.clone();
    match tauri::async_runtime::spawn_blocking(move || chat_send_blocking(&app, &text)).await {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(e)) => {
            remember_last_error(&error_app, &e);
            Err(e)
        }
        Err(e) => {
            let message = format!("تعطّل عمل المحادثة في الخلفية: {e}");
            remember_last_error(&error_app, &message);
            Err(message)
        }
    }
}

/// Trim and validate a free Linux command from the UI. Returns the
/// command to run, or an Arabic user-facing reason (empty / too long).
fn normalize_command(raw: &str) -> Result<String, String> {
    let command = raw.trim();
    if command.is_empty() {
        return Err("الأمر فارغ. اكتب أمراً أولاً مثل pwd أو ls.".to_string());
    }
    if command.chars().count() > COMMAND_MAX_CHARS {
        return Err(format!(
            "الأمر طويل جداً (الحد الأقصى {COMMAND_MAX_CHARS} حرفاً). قسّمه إلى أوامر أصغر."
        ));
    }
    Ok(command.to_string())
}

/// Format one free-command run for the single LTR output block: the
/// command once, stdout then stderr (ANSI-free), a truncation note if
/// the shown text was cut, the exit code, and a distinct timeout line.
/// A nonzero guest exit is a normal result here (its output is what
/// the user asked to see), so this always returns the formatted text;
/// only infrastructure failures upstream become `Err`.
fn format_command_output(command: &str, cap: &CapturedOutput) -> String {
    let mut text = format!("$ {command}\n");
    let stdout = strip_ansi(&cap.stdout);
    let stderr = strip_ansi(&cap.stderr);
    let mut body = stdout;
    if !stderr.trim().is_empty() {
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str("[stderr]\n");
        body.push_str(&stderr);
    }
    if body.trim().is_empty() {
        body.push_str("(لا مخرجات)");
    }
    text.push_str(&body);
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let overlong = text.chars().count() > COMMAND_OUTPUT_MAX_CHARS;
    if overlong {
        // Cut the body first (leaving room), so the truncation note
        // and the exit line below always survive.
        let keep = COMMAND_OUTPUT_MAX_CHARS.saturating_sub(200);
        text = text.chars().take(keep).collect();
        if !text.ends_with('\n') {
            text.push('\n');
        }
    }
    if cap.truncated || overlong {
        text.push_str("[تم اقتطاع جزء من المخرجات الطويلة لعرضها هنا]\n");
    }
    text.push_str(&format!("[exit={}]", cap.code));
    if cap.timed_out {
        text.push_str(&format!(
            "\n[انتهت مهلة الأمر بعد {} ثانية وتم إيقافه]",
            COMMAND_TIMEOUT.as_secs()
        ));
    }
    text
}

/// How long the in-Linux connection test may take.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);

/// One TRUE persistent guest shell session for the terminal screen.
/// The guest `/bin/sh` is exec'd directly by proot (no host shell);
/// user lines go only to its stdin, and a unique sentinel line after
/// each input reports `$?`, so cd/env changes persist for the life
/// of the session exactly like a real terminal.
struct TerminalSession {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<String>,
}

/// The single lazily-spawned terminal session (None until first use,
/// and again after exit/timeout/restart cleanup).
static TERMINAL: OnceLock<Mutex<Option<TerminalSession>>> = OnceLock::new();
/// Host pid of the session's proot child, so restart can signal it
/// while a command run holds the session lock.
static TERMINAL_PID: AtomicU32 = AtomicU32::new(0);
/// Set by restart to interrupt a running command promptly.
static TERMINAL_STOP: AtomicBool = AtomicBool::new(false);
/// Monotonic counter making every exit sentinel unique.
static TERMINAL_COUNTER: AtomicU64 = AtomicU64::new(1);

fn terminal_lock() -> &'static Mutex<Option<TerminalSession>> {
    TERMINAL.get_or_init(|| Mutex::new(None))
}

fn next_sentinel_token() -> String {
    let n = TERMINAL_COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("__OPCODE_RUST_EXIT_{}_{}__", std::process::id(), n)
}

/// Parse a sentinel line printed by the guest shell right after the
/// user's input: `<token>:<exit-code>`. A user command merely
/// printing similar text cannot forge the per-command token.
fn parse_sentinel(line: &str, token: &str) -> Option<String> {
    let trimmed = line.trim();
    let suffix = trimmed.strip_prefix(token)?.strip_prefix(':')?.trim();
    if suffix.is_empty() {
        return None;
    }
    let digits = suffix.strip_prefix('-').unwrap_or(suffix);
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        Some(suffix.to_string())
    } else {
        None
    }
}

fn signal_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    for program in ["/system/bin/kill", "/bin/kill", "kill"] {
        let ok = Command::new(program)
            .args(["-9", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            break;
        }
    }
}

/// Spawn the persistent guest shell: proot execs
/// `/bin/sh -c 'exec 2>&1; exec /bin/sh'` directly (no host shell),
/// stdin/stdout piped, guest stderr merged into its stdout by the
/// shell itself, same clean env/bindings/DNS repair as every other
/// guest command. Off-device proof (x64 rootfs + host proot): one
/// such session preserved `cd /tmp` (pwd -> /tmp), an exported
/// variable, `echo $((2+3*4))` -> 14 and [exit=127] for an unknown
/// command, all in the SAME shell process (see phase-6 report).
fn spawn_terminal_session(paths: &Paths) -> Result<TerminalSession, String> {
    let argv: Vec<String> = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "exec 2>&1; exec /bin/sh".to_string(),
    ];
    let mut cmd = guest_command(paths, &argv)?;
    cmd.stdin(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("تعذّر تشغيل جلسة الطرفية داخل التطبيق: {e}"))?;
    TERMINAL_PID.store(child.id(), Ordering::SeqCst);
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "تعذّر فتح إدخال جلسة الطرفية.".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "تعذّر التقاط مخرجات جلسة الطرفية.".to_string())?;
    // Bounded channel: a noisy command blocks the reader (which keeps
    // draining the pipe) instead of growing memory without bound;
    // the run loop discards past the capture cap but keeps receiving.
    let (tx, rx) = mpsc::sync_channel::<String>(256);
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut buf: Vec<u8> = Vec::new();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf).into_owned();
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    Ok(TerminalSession { child, stdin, rx })
}

/// Format one persistent-terminal run like the old one-shot output
/// (command once, output, [exit=N]) plus stopped/ended notes. The
/// sentinel's leading blank line is trimmed from the shown output.
fn format_terminal_output(
    command: &str,
    output: &str,
    code: &str,
    timed_out: bool,
    stopped: bool,
    truncated: bool,
) -> String {
    let cleaned = output.trim_end_matches('\n').to_string();
    let cap = CapturedOutput {
        stdout: cleaned,
        stderr: String::new(),
        code: code.to_string(),
        timed_out,
        truncated,
    };
    let mut out = format_command_output(command, &cap);
    if stopped {
        out.push_str("
[أُوقفت الطرفية أثناء التنفيذ]");
    }
    out
}

/// Phase 6 terminal run: send ONE line to the persistent guest shell
/// and wait for its sentinel. Exactly one command runs at a time
/// (the session lock). A nonzero exit (including 127) is normal
/// shown output; `Err` is reserved for infrastructure failures
/// (not provisioned, spawn/write failure). Timeout (180s), restart
/// interruption, and guest EOF (`exit`) all end the session cleanly
/// with the child killed/reaped and no orphans left behind.
fn terminal_run_blocking(app: &AppHandle, raw_command: &str) -> Result<String, String> {
    let command = normalize_command(raw_command)?;
    if command.contains('\n') || command.contains('\r') {
        return Err("اكتب أمراً واحداً في السطر في كل مرة.".to_string());
    }
    let paths = collect_paths(app)?;
    if !paths.is_installed() {
        return Err(
            "بيئة لينكس ليست جاهزة بعد في هذا التطبيق. افتح «الأدوات ← فحص البيئة» وأكمل الإعداد مرة واحدة، ثم أعد تشغيل أمرك."
                .to_string(),
        );
    }
    let mut guard = terminal_lock()
        .lock()
        .map_err(|_| "قفل جلسة الطرفية في حالة غير متوقعة.".to_string())?;

    let alive = match guard.as_mut() {
        Some(sess) => matches!(sess.child.try_wait(), Ok(None)),
        None => false,
    };
    if !alive {
        if let Some(mut old) = guard.take() {
            let _ = old.child.kill();
            let _ = old.child.wait();
        }
        TERMINAL_PID.store(0, Ordering::SeqCst);
        *guard = Some(spawn_terminal_session(&paths)?);
    }
    TERMINAL_STOP.store(false, Ordering::SeqCst);
    let token = next_sentinel_token();
    let sentinel_line = format!("printf '\n{token}:%s\n' \"$?\"");

    let (code, captured, truncated, timed_out, stopped, ended, write_failed) = {
        let sess = guard.as_mut().expect("session just ensured");
        let mut captured = String::new();
        let mut truncated = false;
        let mut code: Option<String> = None;
        let mut timed_out = false;
        let mut stopped = false;
        let mut ended = false;
        let mut write_failed = false;
        if writeln!(sess.stdin, "{command}").is_err()
            || writeln!(sess.stdin, "{sentinel_line}").is_err()
            || sess.stdin.flush().is_err()
        {
            write_failed = true;
            let _ = sess.child.kill();
            let _ = sess.child.wait();
        } else {
            let deadline = Instant::now() + COMMAND_TIMEOUT;
            loop {
                match sess.rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(line) => {
                        if let Some(parsed) = parse_sentinel(&line, &token) {
                            code = Some(parsed);
                            break;
                        }
                        if captured.len() < COMMAND_CAPTURE_MAX_BYTES {
                            captured.push_str(&line);
                        } else {
                            truncated = true;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if TERMINAL_STOP.load(Ordering::SeqCst) {
                            stopped = true;
                            let _ = sess.child.kill();
                            let _ = sess.child.wait();
                            break;
                        }
                        if Instant::now() >= deadline {
                            timed_out = true;
                            let _ = sess.child.kill();
                            let _ = sess.child.wait();
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        ended = true;
                        // The guest shell exited (e.g. user typed
                        // `exit`): reap its real exit code if it is
                        // already available, briefly polling because
                        // stdout closure can race the reap.
                        for _ in 0..20 {
                            match sess.child.try_wait() {
                                Ok(Some(status)) => {
                                    code = Some(
                                        status.code().map(|c| c.to_string()).unwrap_or_else(|| {
                                            "signal".to_string()
                                        }),
                                    );
                                    break;
                                }
                                Ok(None) => {
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                                Err(_) => break,
                            }
                        }
                        if code.is_none() {
                            let _ = sess.child.kill();
                            let _ = sess.child.wait();
                            code = Some("signal".to_string());
                        }
                        break;
                    }
                }
            }
        }
        (code, captured, truncated, timed_out, stopped, ended, write_failed)
    };

    if write_failed || timed_out || stopped || ended {
        *guard = None;
        TERMINAL_PID.store(0, Ordering::SeqCst);
        TERMINAL_STOP.store(false, Ordering::SeqCst);
    }
    if write_failed {
        return Err(
            "توقفت جلسة الطرفية قبل تنفيذ الأمر. اضغط «إعادة تشغيل الطرفية» ثم أعد الأمر."
                .to_string(),
        );
    }
    Ok(format_terminal_output(
        &command,
        &captured,
        &code.unwrap_or_else(|| "signal".to_string()),
        timed_out,
        stopped,
        truncated,
    ))
}

#[tauri::command]
async fn terminal_run(app: AppHandle, command: String) -> Result<String, String> {
    let error_app = app.clone();
    match tauri::async_runtime::spawn_blocking(move || terminal_run_blocking(&app, &command)).await
    {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(e)) => {
            remember_last_error(&error_app, &e);
            Err(e)
        }
        Err(e) => {
            let message = format!("تعطّل تنفيذ أمر الطرفية في الخلفية: {e}");
            remember_last_error(&error_app, &message);
            Err(message)
        }
    }
}

/// Restart the persistent terminal session from /root. Works while
/// idle or while a command is running: the running command is
/// interrupted (it returns its stopped output), then the session is
/// torn down; the next command spawns a fresh shell in /root.
fn terminal_restart_blocking() -> Result<String, String> {
    TERMINAL_STOP.store(true, Ordering::SeqCst);
    let pid = TERMINAL_PID.load(Ordering::SeqCst);
    if pid != 0 {
        signal_pid(pid);
    }
    let mut guard = terminal_lock()
        .lock()
        .map_err(|_| "قفل جلسة الطرفية في حالة غير متوقعة.".to_string())?;
    if let Some(mut sess) = guard.take() {
        let _ = sess.child.kill();
        let _ = sess.child.wait();
    }
    TERMINAL_PID.store(0, Ordering::SeqCst);
    TERMINAL_STOP.store(false, Ordering::SeqCst);
    Ok(TERMINAL_RESTART_MESSAGE.to_string())
}

#[tauri::command]
async fn terminal_restart(app: AppHandle) -> Result<String, String> {
    let error_app = app.clone();
    match tauri::async_runtime::spawn_blocking(terminal_restart_blocking).await {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(e)) => {
            remember_last_error(&error_app, &e);
            Err(e)
        }
        Err(e) => {
            let message = format!("تعذّرت إعادة تشغيل الطرفية في الخلفية: {e}");
            remember_last_error(&error_app, &message);
            Err(message)
        }
    }
}

/// Providers → connection test: resolve opencode.ai from INSIDE the
/// guest Linux (guest_command repairs /etc/resolv.conf first, as in
/// the proven 4b DNS fix) via `getent hosts`. The real result —
/// resolved address or the failure with its exit code — is returned
/// as text for the settings screen; only infrastructure failures
/// (environment not installed, spawn failure) are `Err`.
fn connection_test_blocking(app: &AppHandle) -> Result<String, String> {
    let paths = collect_paths(app)?;
    if !paths.is_installed() {
        return Err(
            "بيئة لينكس ليست جاهزة بعد لاختبار الاتصال. أكمل الإعداد مرة واحدة من «الأدوات ← فحص البيئة» أولاً."
                .to_string(),
        );
    }
    let argv: Vec<String> = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "getent hosts opencode.ai".to_string(),
    ];
    let cmd = guest_command(&paths, &argv)?;
    let cap = run_guest_capture_capped(cmd, None, CONNECTION_TIMEOUT, 64 * 1024)?;
    let mut detail = cap.stdout.clone();
    if !cap.stderr.trim().is_empty() {
        if !detail.is_empty() && !detail.ends_with('\n') {
            detail.push('\n');
        }
        detail.push_str(cap.stderr.trim());
    }
    let detail = detail.trim().to_string();
    let detail = if detail.is_empty() {
        "(لا مخرجات)".to_string()
    } else {
        detail.chars().take(500).collect()
    };
    if cap.timed_out {
        return Ok(format!(
            "اتصال Linux بـ opencode.ai: انتهت المهلة بعد {} ثانية
{detail}
[exit={}]",
            CONNECTION_TIMEOUT.as_secs(),
            cap.code
        ));
    }
    if cap.code == "0" {
        let first = detail.lines().next().unwrap_or("").to_string();
        Ok(format!(
            "اتصال Linux بـ opencode.ai: ناجح
{first}
[exit=0]"
        ))
    } else {
        Ok(format!(
            "اتصال Linux بـ opencode.ai: لم يصل الاسم إلى عنوان (رمز الخروج {})
{detail}
[exit={}]",
            cap.code, cap.code
        ))
    }
}

#[tauri::command]
async fn connection_test(app: AppHandle) -> Result<String, String> {
    let error_app = app.clone();
    match tauri::async_runtime::spawn_blocking(move || connection_test_blocking(&app)).await {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(e)) => {
            remember_last_error(&error_app, &e);
            Err(e)
        }
        Err(e) => {
            let message = format!("تعذّر اختبار الاتصال في الخلفية: {e}");
            remember_last_error(&error_app, &message);
            Err(message)
        }
    }
}

fn setup_and_probe_blocking(app: &AppHandle) -> Result<String, String> {
    let paths = collect_paths(app)?;
    if paths.is_installed() {
        progress(
            app,
            "بيئة لينكس وOpenCode جاهزان مسبقاً داخل التطبيق.".to_string(),
        );
    } else {
        progress(
            app,
            format!(
                "الإعداد الأول: تجهيز بيئة لينكس معزولة (Ubuntu Base {UBUNTU_VERSION}) داخل تخزين التطبيق الخاص، بلا روت."
            ),
        );
        fs::create_dir_all(&paths.cache_dir)
            .map_err(|e| format!("تعذّر إنشاء مجلد التحميل المؤقت: {e}"))?;

        ensure_downloaded(
            app,
            UBUNTU_URL,
            &paths.ubuntu_tar,
            UBUNTU_SHA256,
            &format!("Ubuntu Base {UBUNTU_VERSION} (~30 ميغابايت)"),
        )?;
        progress(
            app,
            "فكّ أرشيف Ubuntu داخل تخزين التطبيق...".to_string(),
        );
        if fs::symlink_metadata(&paths.rootfs).is_ok() {
            fs::remove_dir_all(&paths.rootfs).map_err(|e| {
                format!("تعذّر تنظيف نسخة Ubuntu جزئية سابقة: {e}")
            })?;
        }
        fs::create_dir_all(&paths.rootfs)
            .map_err(|e| format!("تعذّر إنشاء مجلد بيئة لينكس: {e}"))?;
        extract_tar_gz(&paths.ubuntu_tar, &paths.rootfs)?;
        fs::create_dir_all(paths.rootfs.join("tmp"))
            .map_err(|e| format!("تعذّر إنشاء مجلد tmp داخل بيئة لينكس: {e}"))?;
        fs::create_dir_all(paths.rootfs.join("root"))
            .map_err(|e| format!("تعذّر إنشاء مجلد العمل داخل بيئة لينكس: {e}"))?;

        ensure_downloaded(
            app,
            OPENCODE_URL,
            &paths.opencode_tgz,
            OPENCODE_SHA256,
            &format!("OpenCode {OPENCODE_VERSION} (~123 ميغابايت)"),
        )?;
        progress(
            app,
            "استخراج ثنائي OpenCode الحقيقي إلى داخل بيئة لينكس...".to_string(),
        );
        if let Some(parent) = paths.opencode_bin().parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("تعذّر إنشاء مجلد تثبيت OpenCode: {e}"))?;
        }
        extract_opencode_member(&paths.opencode_tgz, &paths.opencode_bin())?;

        let marker_tmp = paths.marker.with_extension("tmp");
        fs::write(&marker_tmp, provisioning_marker_content())
        .map_err(|e| format!("تعذّر حفظ علامة اكتمال الإعداد: {e}"))?;
        fs::rename(&marker_tmp, &paths.marker)
            .map_err(|e| format!("تعذّر حفظ علامة اكتمال الإعداد: {e}"))?;

        // Setup succeeded: free the download caches (the rootfs and the
        // OpenCode binary inside it are what the probe actually uses).
        let _ = fs::remove_file(&paths.ubuntu_tar);
        let _ = fs::remove_file(&paths.opencode_tgz);
        progress(app, "اكتمل الإعداد. الآن تشغيل الفحص...".to_string());
    }

    progress(
        app,
        "تشغيل الفحص داخل بيئة لينكس المعزولة (proot، بلا روت): uname و id و opencode --version و opencode --help"
            .to_string(),
    );
    run_probe(&paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_removes_csi_sequences() {
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m plain"), "red plain");
    }

    #[test]
    fn parse_chat_output_collects_latest_text_per_part() {
        let out = concat!(
            "{\"type\":\"step_start\",\"sessionID\":\"ses_d680dd64dffeRNlzlSfwdBgwPn\",\"part\":{\"id\":\"prt_0\",\"type\":\"step-start\"}}\n",
            "{\"type\":\"text\",\"sessionID\":\"ses_d680dd64dffeRNlzlSfwdBgwPn\",\"part\":{\"id\":\"prt_1\",\"type\":\"text\",\"text\":\"Hel\"}}\n",
            "{\"type\":\"text\",\"sessionID\":\"ses_d680dd64dffeRNlzlSfwdBgwPn\",\"part\":{\"id\":\"prt_1\",\"type\":\"text\",\"text\":\"Hello\"}}\n",
            "{\"type\":\"text\",\"sessionID\":\"ses_d680dd64dffeRNlzlSfwdBgwPn\",\"part\":{\"id\":\"prt_2\",\"type\":\"text\",\"text\":\" world\"}}\n"
        );
        let parsed = parse_chat_output(out);
        assert_eq!(parsed.text, "Hello world");
        assert_eq!(
            parsed.session_id.as_deref(),
            Some("ses_d680dd64dffeRNlzlSfwdBgwPn")
        );
        assert!(parsed.error.is_none());
    }

    #[test]
    fn parse_chat_output_captures_error_event() {
        let out = "{\"type\":\"error\",\"sessionID\":\"ses_d680dd64dffeRNlzlSfwdBgwPn\",\"error\":{\"data\":{\"message\":\"boom\"}}}\n";
        let parsed = parse_chat_output(out);
        assert_eq!(parsed.error.as_deref(), Some("boom"));
        assert!(parsed.text.is_empty());
    }

    #[test]
    fn resolv_conf_repairs_empty_file_and_symlink() {
        let dir = std::env::temp_dir().join(format!(
            "oc-rust-resolv-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("etc")).unwrap();
        let target = dir.join("etc").join("resolv.conf");

        // ubuntu-base ships this exact defect: a 0-byte regular file.
        fs::write(&target, "").unwrap();
        ensure_guest_resolv_conf(&dir).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), GUEST_RESOLV_CONF);

        // Idempotent: a correct file is left untouched.
        ensure_guest_resolv_conf(&dir).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), GUEST_RESOLV_CONF);

        // A symlink (e.g. to a stub-resolver-file) is replaced by a
        // regular file, never followed.
        #[cfg(unix)]
        {
            fs::remove_file(&target).unwrap();
            std::os::unix::fs::symlink("/nonexistent-stub", &target).unwrap();
            ensure_guest_resolv_conf(&dir).unwrap();
            let meta = fs::symlink_metadata(&target).unwrap();
            assert!(meta.file_type().is_file());
            assert!(!meta.file_type().is_symlink());
            assert_eq!(fs::read_to_string(&target).unwrap(), GUEST_RESOLV_CONF);
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(GUEST_RESOLV_CONF.contains("nameserver 1.1.1.1"));
        assert!(GUEST_RESOLV_CONF.contains("nameserver 8.8.8.8"));
        assert!(GUEST_RESOLV_CONF.contains("nameserver 9.9.9.9"));
    }

    #[test]
    fn stderr_head_returns_first_meaningful_lines() {
        let err = "\n\n panic: thread 'main' exploded at src/main.rs:42 \nsecond line\nthird\nfourth\nfifth\nsixth\nseventh\neighth\nninth (must be cut)\nhttps://bun.report/1.4.4/xyz\n";
        let head = stderr_head(err);
        assert!(head.starts_with("panic:"));
        assert!(head.contains("second line"));
        assert!(!head.contains("ninth"));
        assert!(!head.contains("bun.report"));
        assert_eq!(head.lines().count(), 8);
    }

    #[test]
    fn parse_chat_output_captures_last_retry_message() {
        let out = concat!(
            "{\"type\":\"retry\",\"error\":{\"type\":\"provider.transport\",\"message\":\"Can't reach opencode.ai (getaddrinfo EAI_AGAIN opencode.ai)\"}}\n",
            "{\"type\":\"retry\",\"attempt\":3,\"error\":{\"message\":\"attempt 3 still unreachable\"}}\n"
        );
        let parsed = parse_chat_output(out);
        assert_eq!(
            parsed.last_retry.as_deref(),
            Some("attempt 3 still unreachable")
        );
        assert!(parsed.error.is_none());
        assert!(parsed.text.is_empty());
    }

    fn sample_cap(stdout: &str, stderr: &str, code: &str, timed_out: bool) -> CapturedOutput {
        CapturedOutput {
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            code: code.to_string(),
            timed_out,
            truncated: false,
        }
    }

    #[test]
    fn command_output_shows_command_output_and_exit() {
        // The exact arithmetic example from the phase-5 plan.
        let cap = sample_cap("14\n", "", "0", false);
        let out = format_command_output("echo $((2+3*4))", &cap);
        assert!(out.starts_with("$ echo $((2+3*4))\n14\n"), "{out}");
        assert!(out.ends_with("[exit=0]"), "{out}");
        assert_eq!(out.matches("[exit=0]").count(), 1);
    }

    #[test]
    fn command_output_nonzero_exit_shows_stderr_and_exit() {
        let cap = sample_cap("", "sh: 1: nosuchcmd: not found\n", "127", false);
        let out = format_command_output("nosuchcmd", &cap);
        assert!(out.contains("[stderr]"), "{out}");
        assert!(out.contains("not found"), "{out}");
        assert!(out.ends_with("[exit=127]"), "{out}");
    }

    #[test]
    fn command_output_timeout_is_distinguished_from_exit() {
        let cap = sample_cap("partial\n", "", "signal", true);
        let out = format_command_output("sleep 9999", &cap);
        assert!(out.contains("partial"), "{out}");
        assert!(out.contains("[exit=signal]"), "{out}");
        assert!(out.contains("انتهت مهلة الأمر"), "{out}");
    }

    #[test]
    fn command_output_truncates_very_long_output() {
        let big = "x".repeat(COMMAND_OUTPUT_MAX_CHARS * 3);
        let cap = sample_cap(&big, "", "0", false);
        let out = format_command_output("yes x", &cap);
        assert!(out.chars().count() <= COMMAND_OUTPUT_MAX_CHARS + 64, "{}", out.chars().count());
        assert!(out.contains("تم اقتطاع"), "{out}");
        // The exit line survives truncation and appears once.
        assert_eq!(out.matches("[exit=0]").count(), 1);
        assert!(out.ends_with("[exit=0]"), "{out}");
    }

    #[test]
    fn command_validation_rejects_empty_and_overlong() {
        assert_eq!(
            normalize_command("  ").unwrap_err().starts_with("الأمر فارغ"),
            true
        );
        assert_eq!(normalize_command("  pwd  ").unwrap(), "pwd");
        let over = "a".repeat(COMMAND_MAX_CHARS + 1);
        assert!(normalize_command(&over).unwrap_err().contains("طويل جداً"));
    }

    #[test]
    fn terminal_sentinel_parse_requires_exact_token() {
        let token = "__OPCODE_RUST_EXIT_4242_7__";
        assert_eq!(
            parse_sentinel(&format!("{token}:127\n"), &token).as_deref(),
            Some("127")
        );
        assert_eq!(
            parse_sentinel(&format!("{token}:0"), &token).as_deref(),
            Some("0")
        );
        assert!(parse_sentinel("__OPCODE_RUST_EXIT_1_1__:0\n", &token).is_none());
        assert!(parse_sentinel(&format!("{token}:junk\n"), &token).is_none());
        assert!(parse_sentinel("just output\n", &token).is_none());
    }

    #[test]
    fn terminal_format_shows_command_output_once_and_exit() {
        let out = format_terminal_output("echo $((2+3*4))", "14\n\n", "0", false, false, false);
        assert!(out.starts_with("$ echo $((2+3*4))\n14\n"), "{out}");
        assert!(out.ends_with("[exit=0]"), "{out}");
        assert_eq!(out.matches("[exit=0]").count(), 1);
    }

    #[test]
    fn terminal_format_stopped_and_nonzero() {
        let out = format_terminal_output("sleep 9999", "partial\n", "signal", true, false, false);
        assert!(out.contains("partial"), "{out}");
        assert!(out.contains("انتهت مهلة الأمر"), "{out}");
        let stopped = format_terminal_output("sleep 9999", "", "signal", false, true, false);
        assert!(stopped.contains("أُوقفت الطرفية أثناء التنفيذ"), "{stopped}");
        let nz = format_terminal_output("nosuchcmd", "not found\n", "127", false, false, false);
        assert!(nz.ends_with("[exit=127]"), "{nz}");
    }

    #[test]
    fn settings_validation_accepts_only_known_values() {
        assert!(valid_policy_mode("always"));
        assert!(valid_policy_mode("sensitive"));
        assert!(valid_policy_mode("direct"));
        assert!(!valid_policy_mode(""));
        assert!(!valid_policy_mode("root"));
        assert!(valid_text_size("normal"));
        assert!(valid_text_size("large"));
        assert!(!valid_text_size("huge"));
    }

    #[test]
    fn parse_chat_output_collects_thinking_and_retry_activities() {
        let out = concat!(
            "{\"type\":\"retry\",\"timestamp\":1000,\"error\":{\"message\":\"Can't reach opencode.ai\"}}\n",
            "{\"type\":\"retry\",\"timestamp\":1100,\"error\":{\"message\":\"still unreachable\"}}\n",
            "{\"type\":\"step_start\",\"timestamp\":1200,\"part\":{\"id\":\"prt_0\"}}\n",
            "{\"type\":\"step_finish\",\"timestamp\":2700,\"part\":{\"tokens\":{\"reasoning\":42}}}\n",
            "{\"type\":\"text\",\"timestamp\":2800,\"part\":{\"id\":\"prt_1\",\"text\":\"الجواب\"}}\n"
        );
        let parsed = parse_chat_output(out);
        assert_eq!(parsed.text, "الجواب");
        assert_eq!(parsed.activities.len(), 2, "{:#?}", parsed.activities);
        assert_eq!(parsed.activities[0].kind, "retry");
        assert_eq!(parsed.activities[0].detail, "still unreachable");
        assert_eq!(parsed.activities[1].kind, "thinking");
        assert_eq!(parsed.activities[1].label, "التفكير");
        assert_eq!(parsed.activities[1].duration_ms, Some(1500));
        assert!(parsed.activities[1].detail.contains("42"));
    }

    #[test]
    fn session_id_validation() {
        assert!(valid_session_id("ses_d680dd64dffeRNlzlSfwdBgwPn"));
        assert!(!valid_session_id("abc"));
        assert!(!valid_session_id("ses_short"));
        assert!(!valid_session_id("ses_bad id!"));
    }

    #[test]
    fn marker_is_keyed_to_content_pins_only() {
        // Exact current contents count as installed...
        assert!(marker_content_matches(&provisioning_marker_content()));
        // ...a trailing newline difference does not matter...
        assert!(marker_content_matches(
            &provisioning_marker_content().trim_end().to_string()
        ));
        // ...but any older/other content pin does not. The app's own
        // version (0.3.x) intentionally plays no part in this value, so
        // UI-only updates keep reusing the on-device rootfs.
        assert!(!marker_content_matches("ubuntu=22.04\nopencode=2.4.3\n"));
        assert!(!marker_content_matches("ubuntu=24.04.5\nopencode=2.4.2\n"));
        assert!(!marker_content_matches(""));
        assert!(provisioning_marker_content().contains(UBUNTU_VERSION));
        assert!(provisioning_marker_content().contains(OPENCODE_VERSION));
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![probe_status, setup_and_probe, chat_send, settings_snapshot, save_settings, reset_chat_session, open_app_permissions, connection_test, terminal_run, terminal_restart])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
