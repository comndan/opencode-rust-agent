//! Phase 3b: run the REAL OpenCode binary on-device, from inside this
//! Tauri/Rust app, in an isolated proot-style Linux userspace.
//! (The phase 3a fixed probe is unchanged; 3b only stabilizes signing,
//! preserves the provisioned rootfs across app updates, and fixes the
//! dark safe-area UI.)
//!
//! Bundled proot (in the APK as native libraries; see THIRD_PARTY.md and
//! the Android workflow) runs a pinned Ubuntu Base rootfs extracted into
//! app-private storage, with the pinned official OpenCode 2.4.3
//! linux-arm64 binary inside it. A fixed, non-interactive probe
//! (uname/id/opencode --version/opencode --help) proves it runs and its
//! real output goes to the chat screen.
//!
//! NOT here: model chat, shell/commands UI, file editing, MCP/plugins,
//! accounts/keys, and any root/su/KernelSU. Downloads are SHA-256
//! verified before anything is unpacked or executed.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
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
// Downloads: allow slow connections, but not an endless trickle.
const DOWNLOAD_BUDGET: Duration = Duration::from_secs(30 * 60);

#[derive(Serialize)]
pub struct ProbeStatus {
    installed: bool,
    detail: String,
}

struct Paths {
    rootfs: PathBuf,
    cache_dir: PathBuf,
    ubuntu_tar: PathBuf,
    opencode_tgz: PathBuf,
    marker: PathBuf,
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

#[tauri::command]
async fn setup_and_probe(app: AppHandle) -> Result<String, String> {
    match tauri::async_runtime::spawn_blocking(move || setup_and_probe_blocking(&app)).await {
        Ok(result) => result,
        Err(e) => Err(format!("تعطّل عمل الإعداد في الخلفية: {e}")),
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

/// Run the ONE fixed probe inside the guest: uname, id, then the real
/// OpenCode binary's --version and first --help lines. No user input,
/// no shell exposed to the UI, no root.
fn run_probe(paths: &Paths) -> Result<String, String> {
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

    let script = "echo '== uname =='; uname -m; id; \
                  echo '== opencode --version =='; /usr/local/bin/opencode --version; \
                  echo '== opencode --help =='; /usr/local/bin/opencode --help 2>&1 | head -n 8";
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
        "/bin/sh",
        "-c",
        script,
    ]);
    cmd.env_clear()
        .env("PROOT_LOADER", &loader)
        .env("PROOT_TMP_DIR", &paths.proot_tmp)
        .env("LD_LIBRARY_PATH", &paths.native_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("تعذّر تشغيل proot المضمّن: {e}"))?;
    let mut out_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "تعذّر التقاط مخرجات الفحص.".to_string())?;
    let mut err_pipe = child
        .stderr
        .take()
        .ok_or_else(|| "تعذّر التقاط مخرجات الفحص.".to_string())?;
    let out_thread = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out_pipe.read_to_end(&mut v);
        v
    });
    let err_thread = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err_pipe.read_to_end(&mut v);
        v
    });

    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut timed_out = false;
    loop {
        match child
            .try_wait()
            .map_err(|e| format!("تعذّر انتظار نتيجة الفحص: {e}"))?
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
        .map_err(|e| format!("تعذّر قراءة كود خروج الفحص: {e}"))?;
    let out_bytes = out_thread.join().unwrap_or_default();
    let err_bytes = err_thread.join().unwrap_or_default();

    let mut text = String::from_utf8_lossy(&out_bytes).into_owned();
    let err_text = String::from_utf8_lossy(&err_bytes).into_owned();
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
    let code = status
        .code()
        .map(|c| c.to_string())
        .unwrap_or_else(|| "signal".to_string());
    text.push_str(&format!("\n[exit={code}]"));
    if timed_out {
        text.push_str("\n[انتهت مهلة الفحص وتم إيقافه]");
    }
    Ok(text)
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
        .invoke_handler(tauri::generate_handler![probe_status, setup_and_probe])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
