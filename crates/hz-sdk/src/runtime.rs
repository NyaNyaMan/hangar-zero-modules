use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn new_hidden_command<S: AsRef<OsStr>>(program: S) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Builds a hidden `yt-dlp` command forced into UTF-8 output on Windows pipes.
///
/// PyInstaller builds of `yt-dlp.exe` may ignore `PYTHONUTF8`/`PYTHONIOENCODING`
/// when writing to redirected pipes on Chinese Windows (CP936), so `--encoding utf-8`
/// is passed explicitly alongside the Python UTF-8 environment variables.
pub fn new_ytdlp_command<S: AsRef<OsStr>>(program: S) -> Command {
    let mut cmd = new_hidden_command(program);
    cmd.env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .args(["--encoding", "utf-8"]);
    cmd
}

pub fn resolve_runtime(primary_env: &str, alias_env: &str, binary: &str) -> Option<PathBuf> {
    for key in [primary_env, alias_env] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(binary);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    #[cfg(windows)]
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let links = PathBuf::from(&local_app_data)
            .join("Microsoft")
            .join("WinGet")
            .join("Links")
            .join(binary);
        if links.is_file() {
            return Some(links);
        }
    }

    None
}

pub fn resolve_ffmpeg() -> Option<PathBuf> {
    #[cfg(windows)]
    let binary = "ffmpeg.exe";
    #[cfg(not(windows))]
    let binary = "ffmpeg";
    resolve_runtime("HANGAR_FFMPEG_PATH", "APP_RUNTIME_FFMPEG", binary)
}

pub fn resolve_ytdlp() -> Option<PathBuf> {
    #[cfg(windows)]
    let binary = "yt-dlp.exe";
    #[cfg(not(windows))]
    let binary = "yt-dlp";
    resolve_runtime("HANGAR_YTDLP_PATH", "APP_RUNTIME_YTDLP", binary)
}

pub fn resolve_deno() -> Option<PathBuf> {
    #[cfg(windows)]
    let binary = "deno.exe";
    #[cfg(not(windows))]
    let binary = "deno";
    resolve_runtime("APP_RUNTIME_DENO", "HANGAR_DENO_PATH", binary)
}

pub fn resolve_ffprobe(ffmpeg: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let binary = "ffprobe.exe";
    #[cfg(not(windows))]
    let binary = "ffprobe";

    if let Some(dir) = ffmpeg.parent() {
        let sibling = dir.join(binary);
        if sibling.is_file() {
            return Some(sibling);
        }
    }

    resolve_runtime("HANGAR_FFPROBE_PATH", "APP_RUNTIME_FFPROBE", binary)
}

fn parse_hms_duration(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split(':');
    let h = parts.next()?.parse::<f64>().ok()?;
    let m = parts.next()?.parse::<f64>().ok()?;
    let s = parts.next()?.parse::<f64>().ok()?;
    let total = h * 3600.0 + m * 60.0 + s;
    if total.is_finite() && total > 0.0 {
        Some(total)
    } else {
        None
    }
}

/// Probes media duration in seconds using `ffprobe` first, falling back to
/// parsing `Duration: HH:MM:SS.xx` from `ffmpeg -hide_banner -i <input>`.
pub fn probe_duration_secs(ffmpeg: &Path, input: &Path) -> Option<f64> {
    if let Some(ffprobe) = resolve_ffprobe(ffmpeg) {
        let mut cmd = new_hidden_command(&ffprobe);
        cmd.args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        if let Ok(output) = cmd.output() {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                if let Ok(secs) = text.trim().parse::<f64>() {
                    if secs.is_finite() && secs > 0.0 {
                        return Some(secs);
                    }
                }
            }
        }
    }

    let mut cmd = new_hidden_command(ffmpeg);
    cmd.arg("-hide_banner").arg("-i").arg(input);
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    let output = cmd.output().ok()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr.lines() {
        if let Some(pos) = line.find("Duration:") {
            let after = line[pos + "Duration:".len()..].trim();
            if let Some(token) = after.split(',').next() {
                if let Some(secs) = parse_hms_duration(token) {
                    return Some(secs);
                }
            }
        }
    }
    None
}

/// Parses elapsed seconds from an `ffmpeg -progress pipe:1` line
/// (`out_time_us=`, `out_time_ms=`, or `out_time=HH:MM:SS.ffffff`).
pub fn parse_ffmpeg_progress_us(line: &str) -> Option<f64> {
    let trimmed = line.trim();
    if let Some(val) = trimmed.strip_prefix("out_time_us=") {
        let us = val.trim().parse::<f64>().ok()?;
        if us >= 0.0 {
            return Some(us / 1_000_000.0);
        }
    }
    if let Some(val) = trimmed.strip_prefix("out_time_ms=") {
        let us = val.trim().parse::<f64>().ok()?;
        if us >= 0.0 {
            return Some(us / 1_000_000.0);
        }
    }
    if let Some(val) = trimmed.strip_prefix("out_time=") {
        return parse_hms_duration(val);
    }
    None
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn default_downloads_dir() -> PathBuf {
    #[cfg(windows)]
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(profile).join("Downloads");
        if p.is_dir() {
            return p;
        }
    }
    #[cfg(not(windows))]
    if let Ok(home) = std::env::var("HOME") {
        let p = PathBuf::from(home).join("Downloads");
        if p.is_dir() {
            return p;
        }
    }
    std::env::temp_dir()
}

pub fn sanitize_filename_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        "output".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

pub fn unique_output_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let base = sanitize_filename_stem(stem);
    let clean_ext = ext.trim().trim_start_matches('.');
    let file_name = if clean_ext.is_empty() {
        base.clone()
    } else {
        format!("{base}.{clean_ext}")
    };
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    for n in 1..10_000 {
        let next_name = if clean_ext.is_empty() {
            format!("{base}_{n}")
        } else {
            format!("{base}_{n}.{clean_ext}")
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{base}_{}.{}", std::process::id(), clean_ext))
}

/// Extracts the first `http://` or `https://` URL from arbitrary share text
/// (e.g. Bilibili title + `b23.tv` link), stopping at whitespace, control chars,
/// or non-ASCII/CJK characters and trimming trailing sticky punctuation/brackets.
pub fn extract_url(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let http_pos = lower.find("http://");
    let https_pos = lower.find("https://");
    let start = match (http_pos, https_pos) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return None,
    };

    let candidate: String = raw[start..]
        .chars()
        .take_while(|ch| ch.is_ascii() && !ch.is_whitespace() && !ch.is_control())
        .collect();

    const TRAILING_PUNCT: &[char] = &[
        '。', '，', '、', '！', '？', '】', '》', '）', '”', '’', '.', ',', ';', '!', '?', ')', ']',
        '}', '>', '"', '\'',
    ];
    let cleaned = candidate.trim_end_matches(TRAILING_PUNCT);
    let after_scheme = cleaned.split_once("://")?.1;
    let host = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() {
        return None;
    }

    Some(cleaned.to_string())
}

pub fn proxy_summary() -> String {
    for key in [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "ALL_PROXY",
        "https_proxy",
        "http_proxy",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return format!("{key}={trimmed}");
            }
        }
    }
    "direct (no proxy env)".to_string()
}
