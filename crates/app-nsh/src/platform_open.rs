//! Unified cross-platform OS launcher and headless browser detector.
//!
//! Consolidates the 6 scattered process launch / file reveal / terminal spawn / headless capture
//! helpers from `crates/app` into a single shell-injection-safe module:
//! - [`open_workspace_folder`] & [`open_workspace_terminal`]
//! - [`open_file_in_os`] & [`reveal_file_in_os`] (with [`strip_windows_verbatim_prefix`])
//! - [`launch_pi_login_terminal`]
//! - [`detect_headless_browser`] & [`build_headless_screenshot_args`]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

static HEADLESS_BROWSER_BIN: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Environment variable used to pass a custom Pi binary path into an interactive login shell
/// without interpolating arbitrary path characters into a command string.
pub const PI_LOGIN_BIN_ENV: &str = "SB_PI_LOGIN_BIN";

/// Resolves `raw_path` to an existing local directory (falling back to parent if `raw_path` is a file).
pub fn resolve_existing_dir(raw_path: &str) -> Result<PathBuf, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("当前会话没有可用的本地工作区路径".to_string());
    }
    let candidate = Path::new(trimmed);
    if !candidate.exists() {
        return Err(format!("本地目录不存在：{trimmed}"));
    }
    if candidate.is_dir() {
        return Ok(candidate.to_path_buf());
    }
    if let Some(parent) = candidate.parent()
        && parent.is_dir()
    {
        return Ok(parent.to_path_buf());
    }
    Err(format!("路径不是有效目录：{trimmed}"))
}

/// Strips Windows verbatim prefixes (`\\?\C:\...` -> `C:\...`, `\\?\UNC\server\share` -> `\\server\share`)
/// while leaving standard, relative, or non-Windows paths untouched.
pub fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        // Preserve the share root. "UNC\server\share" alone is a relative path.
        if stripped
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"UNC\"))
        {
            return PathBuf::from(format!(r"\\{}", &stripped[4..]));
        }
        if stripped.as_bytes().get(1) == Some(&b':') {
            return PathBuf::from(stripped);
        }
    }
    path
}

/// Converts a local filesystem path into an RFC 3986 percent-encoded `file:///` URL.
pub fn file_path_to_file_url(path: &Path) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let abs = std::fs::canonicalize(path)
        .map(strip_windows_verbatim_prefix)
        .unwrap_or_else(|_| strip_windows_verbatim_prefix(path.to_path_buf()));
    let raw = abs.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 16);
    if raw.starts_with('/') {
        encoded.push_str("file://");
    } else {
        encoded.push_str("file:///");
    }
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                encoded.push(b as char)
            }
            _ => {
                encoded.push('%');
                encoded.push(HEX[(b >> 4) as usize] as char);
                encoded.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    encoded
}

/// Builds platform-ordered system terminal launch candidates (`WO-048 AC-3`).
/// Never interpolates `dir` into a shell string.
pub fn terminal_command_candidates(dir: &Path) -> Vec<(&'static str, Vec<OsString>)> {
    #[cfg(windows)]
    {
        vec![
            ("wt.exe", vec!["-d".into(), dir.as_os_str().to_os_string()]),
            ("powershell.exe", vec!["-NoExit".into()]),
            ("cmd.exe", vec!["/K".into()]),
        ]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        vec![
            ("x-terminal-emulator", Vec::new()),
            (
                "gnome-terminal",
                vec!["--working-directory".into(), dir.as_os_str().to_os_string()],
            ),
            (
                "konsole",
                vec!["--workdir".into(), dir.as_os_str().to_os_string()],
            ),
            (
                "xfce4-terminal",
                vec!["--working-directory".into(), dir.as_os_str().to_os_string()],
            ),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        let app = if Path::new("/Applications/iTerm.app").is_dir() {
            "iTerm"
        } else if Path::new("/Applications/Ghostty.app").is_dir() {
            "Ghostty"
        } else {
            "Terminal"
        };
        let target = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        vec![(
            "open",
            vec!["-a".into(), app.into(), target.into_os_string()],
        )]
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = dir;
        Vec::new()
    }
}

/// Builds platform-ordered OS file manager launch candidates (`WO-048 AC-3`).
pub fn folder_command_candidates(dir: &Path) -> Vec<(&'static str, Vec<OsString>)> {
    #[cfg(windows)]
    {
        vec![("explorer.exe", vec![dir.as_os_str().to_os_string()])]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        vec![("xdg-open", vec![target.into_os_string()])]
    }
    #[cfg(target_os = "macos")]
    {
        let target = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        vec![("open", vec![target.into_os_string()])]
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = dir;
        Vec::new()
    }
}

fn spawn_first_available_command(
    dir: &Path,
    candidates: Vec<(&'static str, Vec<OsString>)>,
    extra_env: Option<(&str, &std::ffi::OsStr)>,
    needs_console_fallback: bool,
) -> Result<&'static str, String> {
    let mut last_error: Option<(&'static str, std::io::Error)> = None;
    for (program, args) in candidates {
        let mut cmd = std::process::Command::new(program);
        cmd.args(&args).current_dir(dir);
        if let Some((k, v)) = extra_env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        if needs_console_fallback && program != "wt.exe" {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
            cmd.creation_flags(CREATE_NEW_CONSOLE);
        }
        #[cfg(not(windows))]
        let _ = needs_console_fallback;
        match cmd.spawn() {
            Ok(child) => {
                #[cfg(unix)]
                {
                    let mut child = child;
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
                #[cfg(not(unix))]
                {
                    drop(child);
                }
                return Ok(program);
            }
            Err(err) => {
                last_error = Some((program, err));
            }
        }
    }
    match last_error {
        Some((program, err)) => Err(format!("无法启动 {program}：{err}")),
        None => Err("当前平台暂不支持该快捷操作".to_string()),
    }
}

/// Opens `path` in the OS file manager without shell interpolation.
pub fn open_workspace_folder(path: &str) -> Result<&'static str, String> {
    let dir = resolve_existing_dir(path)?;
    let cleaned = strip_windows_verbatim_prefix(dir);
    spawn_first_available_command(&cleaned, folder_command_candidates(&cleaned), None, false)
}

/// Opens an interactive system terminal at `path` without shell interpolation.
pub fn open_workspace_terminal(path: &str) -> Result<&'static str, String> {
    let dir = resolve_existing_dir(path)?;
    let cleaned = strip_windows_verbatim_prefix(dir);
    spawn_first_available_command(&cleaned, terminal_command_candidates(&cleaned), None, true)
}

/// Platform target selector for [`build_reveal_command_spec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevealPlatform {
    Windows,
    MacOs,
    Xdg,
}

/// Pure command spec for revealing a file in the platform's file manager.
pub fn build_reveal_command_spec(path: &Path, platform: RevealPlatform) -> (String, Vec<String>) {
    match platform {
        RevealPlatform::MacOs => (
            "open".into(),
            vec!["-R".into(), path.to_string_lossy().into_owned()],
        ),
        RevealPlatform::Windows => {
            let cleaned = strip_windows_verbatim_prefix(path.to_path_buf());
            let win_path = cleaned.to_string_lossy().replace('/', "\\");
            if win_path.contains(',') {
                // `explorer.exe /select,<path>` splits on literal commas; fall back to opening
                // the directory directly so paths containing commas never fail or mis-target.
                let fallback = if cleaned.is_dir() {
                    win_path
                } else {
                    cleaned
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| p.to_string_lossy().replace('/', "\\"))
                        .unwrap_or(win_path)
                };
                ("explorer.exe".to_string(), vec![fallback])
            } else {
                (
                    "explorer.exe".to_string(),
                    vec![format!("/select,{win_path}")],
                )
            }
        }
        RevealPlatform::Xdg => {
            let parent = if path.is_dir() {
                path.to_path_buf()
            } else {
                path.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| path.to_path_buf())
            };
            (
                "xdg-open".to_string(),
                vec![parent.to_string_lossy().to_string()],
            )
        }
    }
}

/// Opens a local file with the OS default application (zero shell interpolation).
pub fn open_file_in_os(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("文件不存在：{}", path.display()));
    }
    let resolved = std::fs::canonicalize(path)
        .map(strip_windows_verbatim_prefix)
        .unwrap_or_else(|_| strip_windows_verbatim_prefix(path.to_path_buf()));
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(&resolved)
            .spawn()
            .map_err(|e| format!("打开文件失败：{e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "macos")]
        let opener = "open";
        #[cfg(not(target_os = "macos"))]
        let opener = "xdg-open";
        let mut child = std::process::Command::new(opener)
            .arg(&resolved)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("打开文件失败：{e}"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

/// Selects a local file in Explorer or Finder, or opens its parent with `xdg-open`.
pub fn reveal_file_in_os(path: &Path) -> Result<(), String> {
    let target = if path.exists() {
        std::fs::canonicalize(path)
            .map(strip_windows_verbatim_prefix)
            .unwrap_or_else(|_| strip_windows_verbatim_prefix(path.to_path_buf()))
    } else if let Some(parent) = path.parent().filter(|p| p.exists()) {
        std::fs::canonicalize(parent)
            .map(strip_windows_verbatim_prefix)
            .unwrap_or_else(|_| strip_windows_verbatim_prefix(parent.to_path_buf()))
    } else {
        return Err(format!("路径不存在：{}", path.display()));
    };

    let platform = if cfg!(windows) {
        RevealPlatform::Windows
    } else if cfg!(target_os = "macos") {
        RevealPlatform::MacOs
    } else {
        RevealPlatform::Xdg
    };
    let (bin, args) = build_reveal_command_spec(&target, platform);
    #[cfg(windows)]
    {
        std::process::Command::new(bin)
            .args(args)
            .spawn()
            .map_err(|e| format!("打开所在位置失败：{e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let mut child = std::process::Command::new(bin)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("打开所在位置失败：{e}"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(any(target_os = "macos", test))]
fn posix_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

#[cfg(any(target_os = "macos", test))]
pub fn macos_pi_login_osascript_args(pi_bin: Option<&Path>, dir: &Path) -> Vec<OsString> {
    let raw_dir = dir.to_string_lossy();
    let target = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let target_str = target.to_string_lossy();
    let pi_cmd = match pi_bin {
        Some(bin) => {
            let bin_str = bin.to_string_lossy();
            if bin_str.trim().is_empty() || bin_str.contains(['\r', '\n', '\0']) {
                "pi".to_string()
            } else {
                posix_single_quote(&bin_str)
            }
        }
        None => "pi".to_string(),
    };
    let shell_cmd =
        if raw_dir.contains(['\r', '\n', '\0']) || target_str.contains(['\r', '\n', '\0']) {
            pi_cmd
        } else {
            let sh_dir = posix_single_quote(&target_str);
            format!("cd {sh_dir} && {pi_cmd}")
        };
    vec![
        "-e".into(),
        "on run argv".into(),
        "-e".into(),
        "tell application \"Terminal\"".into(),
        "-e".into(),
        "activate".into(),
        "-e".into(),
        "do script (item 1 of argv)".into(),
        "-e".into(),
        "end tell".into(),
        "-e".into(),
        "end run".into(),
        "--".into(),
        shell_cmd.into(),
    ]
}

/// Builds platform-ordered terminal launch candidates that open at `dir` and pre-launch `pi`
/// (or custom `pi_bin` via [`PI_LOGIN_BIN_ENV`] / positional argument — never shell-interpolating paths).
pub fn pi_login_terminal_command_candidates(
    pi_bin: Option<&Path>,
    dir: &Path,
) -> Vec<(&'static str, Vec<OsString>)> {
    let has_custom_bin = pi_bin.is_some_and(|p| !p.as_os_str().is_empty());

    #[cfg(windows)]
    {
        let _ = dir;
        let ps_cmd = if has_custom_bin {
            format!("& $env:{PI_LOGIN_BIN_ENV}")
        } else {
            "pi".to_string()
        };
        let cmd_exec = if has_custom_bin {
            format!("\"%{}%\"", PI_LOGIN_BIN_ENV)
        } else {
            "pi".to_string()
        };
        vec![
            (
                "wt.exe",
                vec![
                    "-d".into(),
                    ".".into(),
                    "--".into(),
                    "powershell.exe".into(),
                    "-NoExit".into(),
                    "-Command".into(),
                    ps_cmd.clone().into(),
                ],
            ),
            (
                "powershell.exe",
                vec!["-NoExit".into(), "-Command".into(), ps_cmd.into()],
            ),
            ("cmd.exe", vec!["/K".into(), cmd_exec.into()]),
        ]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let script = if has_custom_bin {
            format!("\"${{{PI_LOGIN_BIN_ENV}:-pi}}\"; exec \"${{SHELL:-sh}}\"")
        } else {
            "pi; exec \"${SHELL:-sh}\"".to_string()
        };
        vec![
            (
                "x-terminal-emulator",
                vec![
                    "-e".into(),
                    "sh".into(),
                    "-lc".into(),
                    script.clone().into(),
                ],
            ),
            (
                "gnome-terminal",
                vec![
                    "--working-directory".into(),
                    dir.as_os_str().to_os_string(),
                    "--".into(),
                    "sh".into(),
                    "-lc".into(),
                    script.clone().into(),
                ],
            ),
            (
                "konsole",
                vec![
                    "--workdir".into(),
                    dir.as_os_str().to_os_string(),
                    "-e".into(),
                    "sh".into(),
                    "-lc".into(),
                    script.clone().into(),
                ],
            ),
            (
                "xfce4-terminal",
                vec![
                    "--working-directory".into(),
                    dir.as_os_str().to_os_string(),
                    "-e".into(),
                    format!("sh -lc '{script}'").into(),
                ],
            ),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        let _ = has_custom_bin;
        vec![("osascript", macos_pi_login_osascript_args(pi_bin, dir))]
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (has_custom_bin, dir);
        Vec::new()
    }
}

/// Launches an interactive system terminal pre-running `pi_bin` (or `pi` on `PATH`) at `cwd`.
pub fn launch_pi_login_terminal(
    pi_bin: Option<&Path>,
    cwd: Option<&Path>,
) -> Result<&'static str, String> {
    let dir = match cwd {
        Some(path) if !path.as_os_str().is_empty() => resolve_existing_dir(&path.to_string_lossy())
            .or_else(|_| std::env::current_dir().map_err(|e| e.to_string()))?,
        _ => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let cleaned_dir = strip_windows_verbatim_prefix(dir);
    let cleaned_bin = pi_bin
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| strip_windows_verbatim_prefix(p.to_path_buf()));
    let candidates = pi_login_terminal_command_candidates(cleaned_bin.as_deref(), &cleaned_dir);
    let env_pair = cleaned_bin
        .as_deref()
        .map(|bin| (PI_LOGIN_BIN_ENV, bin.as_os_str()));
    spawn_first_available_command(&cleaned_dir, candidates, env_pair, true)
}

/// Resolves the system thumbnail cache directory `<cache_root>/gpui-harness-workbench/thumbs`.
pub fn html_thumb_cache_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA")
            && !local.is_empty()
        {
            return PathBuf::from(local)
                .join("gpui-harness-workbench")
                .join("thumbs");
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::home_dir() {
        return home.join("Library/Caches/gpui-harness-workbench/thumbs");
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME")
            && !xdg.is_empty()
        {
            return PathBuf::from(xdg)
                .join("gpui-harness-workbench")
                .join("thumbs");
        }
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home)
                .join(".cache")
                .join("gpui-harness-workbench")
                .join("thumbs");
        }
    }
    std::env::temp_dir()
        .join("gpui-harness-workbench")
        .join("thumbs")
}

/// Reads `(mtime_secs, mtime_nanos, len)` file metadata fingerprint for cache invalidation.
///
/// NOTE (`P2-07`): performs synchronous filesystem `metadata` I/O — call exclusively from
/// background `blocking` tasks, NEVER from UI event handlers or render closures.
pub fn file_cache_fingerprint(path: &Path) -> Option<(u64, u32, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let dur = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();
    Some((dur.as_secs(), dur.subsec_nanos(), meta.len()))
}

/// Canonicalizes `path`, verifies it is a regular file, and captures its cache fingerprint in a
/// single background-only helper (`P2-07`). Call exclusively from `blocking` tasks.
pub fn canonicalize_regular_file_with_fingerprint_blocking(
    path: &Path,
) -> Result<(PathBuf, Option<(u64, u32, u64)>), String> {
    let canon = std::fs::canonicalize(path).map_err(|err| format!("无法访问目标文件：{err}"))?;
    let meta = std::fs::metadata(&canon).map_err(|err| format!("无法读取目标文件元数据：{err}"))?;
    if !meta.is_file() {
        return Err("目标路径不是普通文件".to_owned());
    }
    let dur = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();
    Ok((canon, Some((dur.as_secs(), dur.subsec_nanos(), meta.len()))))
}

/// Detects an installed local Edge / Chromium / Chrome executable once per process.
pub fn detect_headless_browser() -> Option<PathBuf> {
    HEADLESS_BROWSER_BIN
        .get_or_init(|| {
            #[cfg(windows)]
            {
                let mut candidates: Vec<PathBuf> = vec![
                    PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
                    PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
                    PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
                    PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
                ];
                if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
                    candidates.push(
                        PathBuf::from(&local_app)
                            .join("Google")
                            .join("Chrome")
                            .join("Application")
                            .join("chrome.exe"),
                    );
                    candidates.push(
                        PathBuf::from(&local_app)
                            .join("Microsoft")
                            .join("Edge")
                            .join("Application")
                            .join("msedge.exe"),
                    );
                }
                for cand in candidates {
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
                find_in_path(&["msedge.exe", "chrome.exe", "chromium.exe"])
            }
            #[cfg(target_os = "macos")]
            {
                let user_apps = std::env::home_dir().map(|home| home.join("Applications"));
                for root in std::iter::once(PathBuf::from("/Applications")).chain(user_apps) {
                    for name in [
                        "Google Chrome",
                        "Microsoft Edge",
                        "Brave Browser",
                        "Chromium",
                    ] {
                        let bin = root.join(format!("{name}.app/Contents/MacOS/{name}"));
                        if bin.is_file() {
                            return Some(bin);
                        }
                    }
                }
                find_in_path(&[
                    "google-chrome",
                    "microsoft-edge",
                    "brave-browser",
                    "chromium",
                    "chromium-browser",
                    "google-chrome-stable",
                    "microsoft-edge-stable",
                    "Google Chrome",
                    "Microsoft Edge",
                    "Brave Browser",
                    "Chromium",
                ])
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                let candidates = [
                    "/usr/bin/chromium",
                    "/usr/bin/chromium-browser",
                    "/usr/bin/google-chrome",
                    "/usr/bin/google-chrome-stable",
                    "/usr/bin/microsoft-edge",
                    "/usr/bin/microsoft-edge-stable",
                    "/snap/bin/chromium",
                ];
                for cand in candidates {
                    let p = PathBuf::from(cand);
                    if p.is_file() {
                        return Some(p);
                    }
                }
                find_in_path(&[
                    "chromium",
                    "chromium-browser",
                    "google-chrome",
                    "google-chrome-stable",
                    "microsoft-edge",
                ])
            }
        })
        .clone()
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Calendar components in the host's local timezone (`F8` shared helper for `208`/`214`/`215`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// Returns the current host local date and time `(year, month, day, hour, minute, second)`
/// using Win32 `GetLocalTime` on Windows and `libc::localtime_r` on Unix (`F8`, `Prep-D`).
pub fn local_now_ymd_hms() -> LocalDateTime {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTime);
        }

        let mut st = SystemTime::default();
        // SAFETY: `st` is a valid mutable stack-allocated `SYSTEMTIME`.
        unsafe {
            GetLocalTime(&mut st);
        }
        LocalDateTime {
            year: i32::from(st.year),
            month: u32::from(st.month),
            day: u32::from(st.day),
            hour: u32::from(st.hour),
            minute: u32::from(st.minute),
            second: u32::from(st.second),
        }
    }
    #[cfg(unix)]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        unix_secs_to_local_ymd_hms(secs).unwrap_or(LocalDateTime {
            year: 1970,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        })
    }
    #[cfg(not(any(windows, unix)))]
    {
        LocalDateTime {
            year: 1970,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        }
    }
}

/// Converts Unix epoch seconds (`secs` since `1970-01-01T00:00:00Z`) into host local calendar
/// components (`year, month, day, hour, minute, second`) using zero extra crate dependencies (`F8`).
pub fn unix_secs_to_local_ymd_hms(secs: i64) -> Option<LocalDateTime> {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct FileTime {
            low_date_time: u32,
            high_date_time: u32,
        }

        #[repr(C)]
        #[derive(Default)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn FileTimeToSystemTime(
                lp_file_time: *const FileTime,
                lp_system_time: *mut SystemTime,
            ) -> i32;
            fn SystemTimeToTzSpecificLocalTime(
                lp_time_zone_information: *const std::ffi::c_void,
                lp_universal_time: *const SystemTime,
                lp_local_time: *mut SystemTime,
            ) -> i32;
        }

        // Windows FILETIME counts 100ns ticks since 1601-01-01T00:00:00Z.
        const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
        let ticks = u64::try_from(secs.checked_add(EPOCH_DIFF_SECS)?)
            .ok()?
            .checked_mul(10_000_000)?;
        let ft = FileTime {
            low_date_time: ticks as u32,
            high_date_time: (ticks >> 32) as u32,
        };
        let mut utc_st = SystemTime::default();
        let mut local_st = SystemTime::default();
        // SAFETY: distinct valid pointers; null timezone selects the active system local timezone.
        unsafe {
            if FileTimeToSystemTime(&ft, &mut utc_st) == 0 {
                return None;
            }
            if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_st, &mut local_st) == 0 {
                return None;
            }
        }
        Some(LocalDateTime {
            year: i32::from(local_st.year),
            month: u32::from(local_st.month),
            day: u32::from(local_st.day),
            hour: u32::from(local_st.hour),
            minute: u32::from(local_st.minute),
            second: u32::from(local_st.second),
        })
    }
    #[cfg(unix)]
    {
        let t = libc::time_t::try_from(secs).ok()?;
        let mut out = std::mem::MaybeUninit::<libc::tm>::zeroed();
        // SAFETY: `libc::localtime_r` writes into our private `libc::tm` buffer and returns
        // null on failure.
        let tm = unsafe {
            let ptr = libc::localtime_r(&t, out.as_mut_ptr());
            if ptr.is_null() {
                return None;
            }
            out.assume_init()
        };
        Some(LocalDateTime {
            year: tm.tm_year.checked_add(1900)?,
            month: u32::try_from(tm.tm_mon.checked_add(1)?).ok()?,
            day: u32::try_from(tm.tm_mday).ok()?,
            hour: u32::try_from(tm.tm_hour).ok()?,
            minute: u32::try_from(tm.tm_min).ok()?,
            second: u32::try_from(tm.tm_sec).ok()?,
        })
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = secs;
        None
    }
}

/// Builds command arguments for capturing a `320×200` static PNG snapshot via headless Chromium/Edge
/// (shared with WO-211 Library HTML snapshots).
pub fn build_headless_screenshot_args(
    headless_flag: &str,
    screenshot_out: &Path,
    profile_dir: &Path,
    file_url: &str,
) -> Vec<String> {
    vec![
        headless_flag.to_string(),
        "--disable-gpu".to_string(),
        "--hide-scrollbars".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-extensions".to_string(),
        "--disable-background-networking".to_string(),
        "--disable-sync".to_string(),
        "--window-size=320,200".to_string(),
        "--force-device-scale-factor=1".to_string(),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--screenshot={}", screenshot_out.display()),
        file_url.to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_windows_verbatim_prefix_handles_drive_unc_and_regular_paths() {
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\dev\repo")),
            PathBuf::from(r"C:\Users\dev\repo")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\file.txt")),
            PathBuf::from(r"\\server\share\file.txt")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"C:\Users\dev\repo")),
            PathBuf::from(r"C:\Users\dev\repo")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from("/home/dev/repo")),
            PathBuf::from("/home/dev/repo")
        );
    }

    #[test]
    fn reveal_command_spec_handles_windows_commas_macos_and_xdg() {
        let (bin, args) = build_reveal_command_spec(
            Path::new(r"\\?\C:\Users\dev\a.txt"),
            RevealPlatform::Windows,
        );
        assert_eq!(bin, "explorer.exe");
        assert_eq!(args, vec![r"/select,C:\Users\dev\a.txt"]);

        let (comma_bin, comma_args) =
            build_reveal_command_spec(Path::new(r"C:\Users\dev\a,b.txt"), RevealPlatform::Windows);
        assert_eq!(comma_bin, "explorer.exe");
        assert_eq!(comma_args, vec![r"C:\Users\dev"]);

        let (mac_bin, mac_args) =
            build_reveal_command_spec(Path::new("/tmp/hello world.txt"), RevealPlatform::MacOs);
        assert_eq!(mac_bin, "open");
        assert_eq!(mac_args, vec!["-R", "/tmp/hello world.txt"]);

        let (xdg_bin, xdg_args) =
            build_reveal_command_spec(Path::new("/tmp/folder/file.rs"), RevealPlatform::Xdg);
        assert_eq!(xdg_bin, "xdg-open");
        assert_eq!(xdg_args, vec!["/tmp/folder"]);
    }

    #[test]
    fn terminal_folder_and_pi_login_candidates_never_interpolate_shell_paths() {
        let tricky = Path::new(r"C:\Users\dev\foo & calc.exe");
        let term = terminal_command_candidates(tricky);
        assert!(!term.is_empty());
        let folder = folder_command_candidates(tricky);
        assert!(!folder.is_empty());

        #[cfg(windows)]
        {
            assert_eq!(term[0].0, "wt.exe");
            assert_eq!(term[1].0, "powershell.exe");
            assert_eq!(term[2].0, "cmd.exe");
            assert_eq!(folder[0].0, "explorer.exe");
        }

        let pi_default = pi_login_terminal_command_candidates(None, tricky);
        assert!(!pi_default.is_empty());
        let pi_custom =
            pi_login_terminal_command_candidates(Some(Path::new(r"D:\My Tools\pi.cmd")), tricky);
        assert!(!pi_custom.is_empty());
        for (_, args) in &pi_custom {
            for arg in args {
                assert!(
                    !arg.to_string_lossy().contains(r"D:\My Tools\pi.cmd")
                        || cfg!(target_os = "macos"),
                    "custom pi binary must not be raw-interpolated into non-macOS shell commands"
                );
            }
        }

        // macOS osascript helper quotes single quotes and strips newline injection attempts.
        let mac_args =
            macos_pi_login_osascript_args(Some(Path::new("/opt/it's/pi")), Path::new("/tmp/a'b"));
        let cmd_str = mac_args.last().unwrap().to_string_lossy();
        assert!(cmd_str.contains("'\\''"));

        let newline_args = macos_pi_login_osascript_args(None, Path::new("/tmp/bad\nrm -rf /"));
        assert_eq!(newline_args.last().unwrap().to_string_lossy(), "pi");
    }

    #[test]
    fn headless_screenshot_args_and_file_url_encoding_are_deterministic() {
        let args = build_headless_screenshot_args(
            "--headless=new",
            Path::new("/tmp/out.png"),
            Path::new("/tmp/profile"),
            "file:///C:/demo/index.html",
        );
        assert_eq!(args.first().map(String::as_str), Some("--headless=new"));
        assert!(args.iter().any(|a| a == "--window-size=320,200"));
        assert!(args.iter().any(|a| a == "--screenshot=/tmp/out.png"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("file:///C:/demo/index.html")
        );

        let encoded = file_path_to_file_url(Path::new(r"C:\demo folder\报告 #1.html"));
        assert!(encoded.starts_with("file:///"));
        assert!(encoded.contains("%20"));
        assert!(encoded.contains("%23"));
    }

    #[test]
    fn local_time_helpers_return_valid_calendar_ranges() {
        let now = local_now_ymd_hms();
        assert!((1970..=2200).contains(&now.year));
        assert!((1..=12).contains(&now.month));
        assert!((1..=31).contains(&now.day));
        assert!(now.hour < 24);
        assert!(now.minute < 60);
        assert!(now.second <= 60);

        let converted = unix_secs_to_local_ymd_hms(1_700_000_000)
            .expect("valid unix epoch timestamp must convert to local datetime");
        assert!((2023..=2024).contains(&converted.year));
        assert!((1..=12).contains(&converted.month));
        assert!((1..=31).contains(&converted.day));
        assert!(converted.hour < 24);
        assert!(converted.minute < 60);
        assert!(converted.second <= 60);
    }
}
