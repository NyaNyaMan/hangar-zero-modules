use std::ffi::OsStr;
use std::path::PathBuf;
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
