use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;

use hz_sdk::{emit_log, new_ytdlp_command, unique_output_path};
use serde::Deserialize;

const EMBEDDED_PLATFORM_RULES: &str =
    include_str!("../../../plugins/ytdlp-plugins/platform_rules.json");

#[derive(Debug, Clone, Deserialize)]
pub struct PlatformInfo {
    #[allow(dead_code)]
    pub id: String,
    pub name: String,
    pub scope: String,
    pub domains: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ErrorHintRule {
    pub pattern: String,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlatformRules {
    #[serde(default)]
    pub cn_direct_domains: Vec<String>,
    #[serde(default)]
    pub platforms: Vec<PlatformInfo>,
    #[serde(default)]
    pub error_hints: Vec<ErrorHintRule>,
}

fn candidate_plugin_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for env_key in ["HANGAR_YTDLP_PLUGINS_DIR", "APP_YTDLP_PLUGINS_DIR"] {
        if let Ok(val) = std::env::var(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                roots.push(PathBuf::from(trimmed));
            }
        }
    }
    #[cfg(windows)]
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data).join("HangarZero");
        roots.push(base.join("ytdlp-plugins"));
        roots.push(base.join("plugins").join("ytdlp-plugins"));
    }
    if let Ok(mod_dir) = std::env::var("HANGAR_MODULE_DIR") {
        let trimmed = mod_dir.trim();
        if !trimmed.is_empty() {
            roots.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            roots.push(parent.to_path_buf());
        }
    }
    roots
}

fn resolve_valid_plugin_dir(candidate: &Path) -> Option<PathBuf> {
    if !candidate.is_dir() {
        return None;
    }
    // Standard layout: `<root>/hz_cn_fixes/yt_dlp_plugins/extractor/*.py` -> pass `<root>`.
    if candidate
        .join("hz_cn_fixes")
        .join("yt_dlp_plugins")
        .join("extractor")
        .is_dir()
    {
        return Some(candidate.to_path_buf());
    }
    // Caller pointed straight at `<pkg>` containing `yt_dlp_plugins/extractor` -> pass parent.
    if candidate.join("yt_dlp_plugins").join("extractor").is_dir() {
        return candidate.parent().map(Path::to_path_buf);
    }
    if let Ok(entries) = fs::read_dir(candidate) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && p.join("yt_dlp_plugins").join("extractor").is_dir() {
                return Some(candidate.to_path_buf());
            }
        }
    }
    None
}

pub fn detect_plugin_dir() -> Option<PathBuf> {
    for root in candidate_plugin_roots() {
        if let Some(valid) = resolve_valid_plugin_dir(&root) {
            return Some(valid);
        }
    }
    None
}

pub fn load_platform_rules() -> PlatformRules {
    for root in candidate_plugin_roots() {
        let candidate = root.join("platform_rules.json");
        if candidate.is_file() {
            if let Ok(raw) = fs::read_to_string(&candidate) {
                if let Ok(parsed) = serde_json::from_str::<PlatformRules>(&raw) {
                    return parsed;
                }
            }
        }
    }
    serde_json::from_str(EMBEDDED_PLATFORM_RULES).unwrap_or(PlatformRules {
        cn_direct_domains: Vec::new(),
        platforms: Vec::new(),
        error_hints: Vec::new(),
    })
}

pub fn extract_url_host(url: &str) -> Option<String> {
    let after_scheme = url.split_once("://")?.1;
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port
        .split(':')
        .next()
        .unwrap_or(host_port)
        .trim()
        .to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    let d = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    host == d || host.ends_with(&format!(".{d}"))
}

pub fn is_cn_direct_url(url: &str, rules: &PlatformRules) -> bool {
    let Some(host) = extract_url_host(url) else {
        return false;
    };
    rules
        .cn_direct_domains
        .iter()
        .any(|d| host_matches_domain(&host, d))
}

pub fn identify_platform<'a>(url: &str, rules: &'a PlatformRules) -> Option<&'a PlatformInfo> {
    let host = extract_url_host(url)?;
    rules
        .platforms
        .iter()
        .find(|p| p.domains.iter().any(|d| host_matches_domain(&host, d)))
}

pub fn is_youtube_url(url: &str) -> bool {
    let Some(host) = extract_url_host(url) else {
        return false;
    };
    host_matches_domain(&host, "youtube.com") || host_matches_domain(&host, "youtu.be")
}

pub fn resolve_default_cookies_file() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let trimmed = local_app_data.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed)
                .join("HangarZero")
                .join("cookies.txt");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Resolves the cookies file to pass to `yt-dlp`:
/// - If `explicit` is non-empty, validates it exists and returns `(path, false)`.
/// - Otherwise falls back to `default_candidate` if present and returns `(path, true)`.
pub fn resolve_cookies_file(
    explicit: &str,
    default_candidate: Option<PathBuf>,
) -> Result<Option<(PathBuf, bool)>, String> {
    let trimmed = explicit.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if !p.is_file() {
            return Err(format!("指定的 cookies.txt 文件不存在: {trimmed}"));
        }
        return Ok(Some((p, false)));
    }
    Ok(default_candidate.filter(|p| p.is_file()).map(|p| (p, true)))
}

pub fn active_proxy_url() -> Option<String> {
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
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn has_active_proxy_env() -> Option<String> {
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
                return Some(format!("{key}={trimmed}"));
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Best,
    P1080,
    P720,
    AudioMp3,
    AudioM4a,
}

impl Quality {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "best" => Ok(Self::Best),
            "1080p" => Ok(Self::P1080),
            "720p" => Ok(Self::P720),
            "audio_mp3" => Ok(Self::AudioMp3),
            "audio_m4a" => Ok(Self::AudioM4a),
            other => Err(format!("不支持的清晰度选项: {other}")),
        }
    }

    pub fn is_audio_only(self) -> bool {
        matches!(self, Self::AudioMp3 | Self::AudioM4a)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Mkv,
}

impl Container {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mp4" => Ok(Self::Mp4),
            "mkv" => Ok(Self::Mkv),
            other => Err(format!("不支持的封装格式: {other}")),
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProgressSnapshot {
    pub percent: f64,
    pub speed: String,
    pub eta: String,
}

#[derive(Debug, Clone, Default)]
pub struct SniffDownloadOptions {
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub cookie_header: Option<String>,
    pub custom_title: Option<String>,
}

pub fn sanitize_filename_title(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches([' ', '.', '_']);
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(80).collect();
    let final_title = truncated.trim_end_matches([' ', '.', '_']).to_string();
    (!final_title.is_empty()).then_some(final_title)
}

#[derive(Debug, Clone)]
pub struct YtdlpFailure {
    pub message: String,
    pub raw_stderr: String,
    pub raw_stdout: String,
}

impl YtdlpFailure {
    pub fn should_trigger_browser_sniff(&self) -> bool {
        should_trigger_browser_sniff(&self.raw_stderr, &self.raw_stdout)
    }
}

pub fn should_trigger_browser_sniff(stderr: &str, stdout: &str) -> bool {
    let combined = format!("{stderr}\n{stdout}").to_ascii_lowercase();
    combined.contains("unsupported url") || combined.contains("no video formats found")
}

#[allow(clippy::too_many_arguments)]
pub fn build_ytdlp_args(
    url: &str,
    quality: Quality,
    container: Container,
    download_subtitles: bool,
    cookies_file: Option<&Path>,
    ffmpeg: Option<&Path>,
    plugin_dir: Option<&Path>,
    deno_path: Option<&Path>,
    bypass_proxy: bool,
    staging_dir: &Path,
    sniff_opts: Option<&SniffDownloadOptions>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    for a in [
        "--newline",
        "--no-mtime",
        "--no-playlist",
        "--progress-template",
        "download:[HZ-PROG] %(progress._percent_str)s|%(progress._speed_str)s|%(progress._eta_str)s",
    ] {
        args.push(a.into());
    }

    if let Some(dir) = plugin_dir {
        args.push("--plugin-dirs".into());
        args.push(dir.as_os_str().to_os_string());
    }
    if let Some(deno) = deno_path {
        args.push("--js-runtimes".into());
        args.push(format!("deno:{}", deno.display()).into());
    }
    if bypass_proxy {
        args.push("--proxy".into());
        args.push("".into());
    }
    if let Some(ff_dir) = ffmpeg.and_then(|p| p.parent()) {
        args.push("--ffmpeg-location".into());
        args.push(ff_dir.as_os_str().to_os_string());
    }
    if let Some(cookies) = cookies_file {
        args.push("--cookies".into());
        args.push(cookies.as_os_str().to_os_string());
    }
    if let Some(sniff) = sniff_opts {
        if let Some(ref referer) = sniff.referer {
            let trimmed = referer.trim();
            if !trimmed.is_empty() {
                args.push("--referer".into());
                args.push(trimmed.into());
            }
        }
        if let Some(ref ua) = sniff.user_agent {
            let trimmed = ua.trim();
            if !trimmed.is_empty() {
                args.push("--user-agent".into());
                args.push(trimmed.into());
            }
        }
        if cookies_file.is_none() {
            if let Some(ref cookie_hdr) = sniff.cookie_header {
                let trimmed = cookie_hdr.trim();
                if !trimmed.is_empty() {
                    args.push("--add-headers".into());
                    args.push(format!("Cookie:{trimmed}").into());
                }
            }
        }
    }
    if is_youtube_url(url) {
        args.push("--sleep-requests".into());
        args.push("1".into());
    }

    match quality {
        Quality::Best => {
            for a in [
                "-f",
                "bv*+ba/b",
                "--merge-output-format",
                container.ext(),
            ] {
                args.push(a.into());
            }
        }
        Quality::P1080 => {
            for a in [
                "-f",
                "bv*[height<=1080]+ba/b[height<=1080]/bv*+ba/b",
                "--merge-output-format",
                container.ext(),
            ] {
                args.push(a.into());
            }
        }
        Quality::P720 => {
            for a in [
                "-f",
                "bv*[height<=720]+ba/b[height<=720]/bv*+ba/b",
                "--merge-output-format",
                container.ext(),
            ] {
                args.push(a.into());
            }
        }
        Quality::AudioMp3 => {
            for a in [
                "-f",
                "ba/b",
                "-x",
                "--audio-format",
                "mp3",
                "--audio-quality",
                "0",
            ] {
                args.push(a.into());
            }
        }
        Quality::AudioM4a => {
            for a in [
                "-f",
                "ba/b",
                "-x",
                "--audio-format",
                "m4a",
                "--audio-quality",
                "0",
            ] {
                args.push(a.into());
            }
        }
    }

    if download_subtitles && !quality.is_audio_only() {
        for a in [
            "--write-subs",
            "--write-auto-subs",
            "--sub-langs",
            "all,-danmaku",
            "--convert-subs",
            "srt",
            "--embed-subs",
        ] {
            args.push(a.into());
        }
    }

    let tmpl = if let Some(title) = sniff_opts
        .and_then(|s| s.custom_title.as_deref())
        .and_then(sanitize_filename_title)
    {
        staging_dir.join(format!("{title}.%(ext)s"))
    } else {
        staging_dir.join("%(title).80B [%(id)s].%(ext)s")
    };
    args.push("-o".into());
    args.push(tmpl.as_os_str().to_os_string());
    args.push(url.into());
    args
}

pub fn parse_progress_line(line: &str) -> Option<ProgressSnapshot> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("[HZ-PROG]") {
        let mut parts = rest.trim().splitn(3, '|');
        let pct_raw = parts.next()?.trim().trim_end_matches('%').trim();
        let percent = pct_raw.parse::<f64>().ok()?.clamp(0.0, 100.0);
        let speed = parts.next().unwrap_or("").trim().to_string();
        let eta = parts.next().unwrap_or("").trim().to_string();
        return Some(ProgressSnapshot {
            percent,
            speed,
            eta,
        });
    }

    if trimmed.starts_with("[download]") {
        if let Some(pct_idx) = trimmed.find('%') {
            let prefix = trimmed[..pct_idx].trim_end();
            let num_token = prefix.split_whitespace().last()?;
            let percent = num_token.parse::<f64>().ok()?.clamp(0.0, 100.0);
            return Some(ProgressSnapshot {
                percent,
                speed: String::new(),
                eta: String::new(),
            });
        }
    }

    None
}

fn is_temp_fragment(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with(".part") || name.contains(".part-") || name.ends_with(".ytdl")
}

pub fn cleanup_part_files(dir: &Path) -> usize {
    let mut removed = 0usize;
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && is_temp_fragment(&p) && fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn move_staging_outputs(staging_dir: &Path, output_dir: &Path) -> Result<Vec<String>, String> {
    fs::create_dir_all(output_dir).map_err(|e| format!("创建输出目录失败: {e}"))?;
    let mut files: Vec<PathBuf> = fs::read_dir(staging_dir)
        .map_err(|e| format!("读取临时下载目录失败: {e}"))?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_file() && !is_temp_fragment(p))
        .collect();
    files.sort();

    let mut moved = Vec::new();
    for src in files {
        let stem = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("video");
        let ext = src.extension().and_then(|s| s.to_str()).unwrap_or("");
        let dst = unique_output_path(output_dir, stem, ext);
        if fs::rename(&src, &dst).is_err() {
            fs::copy(&src, &dst)
                .map_err(|e| format!("移动输出文件失败 ({}): {e}", dst.display()))?;
            let _ = fs::remove_file(&src);
        }
        moved.push(dst.to_string_lossy().to_string());
    }
    Ok(moved)
}

/// Reads newline-delimited lines lossily so non-UTF-8 (e.g. Windows GBK/CP936)
/// bytes in `yt-dlp` stdout/stderr never prematurely terminate stream reading.
fn read_lines_lossy<R: Read, F: FnMut(String)>(reader: R, mut on_line: F) {
    let mut buf_reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match buf_reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                while matches!(buf.last(), Some(b'\n' | b'\r')) {
                    buf.pop();
                }
                let line = String::from_utf8_lossy(&buf).into_owned();
                on_line(line);
            }
            Err(_) => break,
        }
    }
}

pub const WECHAT_CHANNELS_ERROR: &str =
    "微信视频号采用客户端加密视频流，暂不支持通过链接直接解析；若已有本地视频文件，可直接使用格式转换、压制或转 GIF 模块处理。";

pub fn detect_unsupported_platform(
    raw_input: &str,
    extracted_url: Option<&str>,
) -> Option<&'static str> {
    let raw_lower = raw_input.to_ascii_lowercase();
    let url_lower = extracted_url.map(|u| u.to_ascii_lowercase()).unwrap_or_default();

    const WECHAT_MARKERS: &[&str] = &[
        "channels.weixin.qq.com",
        "finder.video.qq.com",
        "weixin://",
    ];
    if WECHAT_MARKERS
        .iter()
        .any(|m| raw_lower.contains(m) || url_lower.contains(m))
    {
        return Some(WECHAT_CHANNELS_ERROR);
    }

    if extracted_url.is_none() && raw_input.contains("视频号") {
        return Some(WECHAT_CHANNELS_ERROR);
    }

    None
}

pub fn summarize_ytdlp_error(stderr_lines: &[String], stdout_lines: &[String]) -> String {
    let error_lines: Vec<&str> = stderr_lines
        .iter()
        .map(|s| s.trim())
        .filter(|s| s.starts_with("ERROR:"))
        .collect();
    if !error_lines.is_empty() {
        let start = error_lines.len().saturating_sub(2);
        return error_lines[start..].join(" | ");
    }

    if !stderr_lines.is_empty() {
        let start = stderr_lines.len().saturating_sub(3);
        return stderr_lines[start..].join(" | ");
    }

    if !stdout_lines.is_empty() {
        let start = stdout_lines.len().saturating_sub(2);
        return stdout_lines[start..].join(" | ");
    }

    String::new()
}

pub fn format_ytdlp_failure(
    exit_code: Option<i32>,
    stderr_lines: &[String],
    stdout_lines: &[String],
    rules: &PlatformRules,
) -> String {
    let code = exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let detail = summarize_ytdlp_error(stderr_lines, stdout_lines);
    let combined_lower = format!("{}\n{detail}", stderr_lines.join("\n")).to_ascii_lowercase();

    if let Some(hint) = rules
        .error_hints
        .iter()
        .find(|h| !h.pattern.trim().is_empty() && combined_lower.contains(&h.pattern.to_ascii_lowercase()))
    {
        if detail.is_empty() {
            format!("{}（yt-dlp exit {code}）", hint.message)
        } else {
            format!("{}（yt-dlp exit {code}: {detail}）", hint.message)
        }
    } else if detail.is_empty() {
        format!("yt-dlp 下载失败（exit {code}）")
    } else {
        format!("yt-dlp 下载失败（exit {code}）: {detail}")
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_ytdlp_download<F>(
    ytdlp: &Path,
    ffmpeg: Option<&Path>,
    plugin_dir: Option<&Path>,
    deno_path: Option<&Path>,
    bypass_proxy: bool,
    rules: &PlatformRules,
    url: &str,
    quality: Quality,
    container: Container,
    download_subtitles: bool,
    cookies_file: Option<&Path>,
    staging_dir: &Path,
    sniff_opts: Option<&SniffDownloadOptions>,
    on_progress: F,
) -> Result<(), YtdlpFailure>
where
    F: Fn(ProgressSnapshot),
{
    let args = build_ytdlp_args(
        url,
        quality,
        container,
        download_subtitles,
        cookies_file,
        ffmpeg,
        plugin_dir,
        deno_path,
        bypass_proxy,
        staging_dir,
        sniff_opts,
    );

    let mut cmd = new_ytdlp_command(ytdlp);
    if bypass_proxy {
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env_remove(key);
        }
    }
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| YtdlpFailure {
        message: format!("启动 yt-dlp 失败 ({}): {e}", ytdlp.display()),
        raw_stderr: String::new(),
        raw_stdout: String::new(),
    })?;

    let stderr_handle = child.stderr.take().map(|stderr| {
        thread::spawn(move || {
            let mut collected: Vec<String> = Vec::new();
            read_lines_lossy(stderr, |line| {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let level = if trimmed.starts_with("ERROR:") {
                        "error"
                    } else {
                        "warn"
                    };
                    emit_log(level, &format!("[yt-dlp] {trimmed}"));
                    collected.push(trimmed.to_string());
                }
            });
            collected
        })
    });

    let mut stdout_tail: Vec<String> = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let mut last_pct = -1.0f64;
        read_lines_lossy(stdout, |line| {
            if let Some(snap) = parse_progress_line(&line) {
                if snap.percent - last_pct >= 0.5 || snap.percent >= 100.0 {
                    last_pct = snap.percent;
                    on_progress(snap);
                }
            } else {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    emit_log("info", &format!("[yt-dlp] {trimmed}"));
                    if stdout_tail.len() >= 10 {
                        stdout_tail.remove(0);
                    }
                    stdout_tail.push(trimmed.to_string());
                }
            }
        });
    }

    let status = child.wait().map_err(|e| YtdlpFailure {
        message: format!("等待 yt-dlp 进程失败: {e}"),
        raw_stderr: String::new(),
        raw_stdout: stdout_tail.join("\n"),
    })?;
    let stderr_lines = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if !status.success() {
        let cleaned = cleanup_part_files(staging_dir);
        if cleaned > 0 {
            emit_log("info", &format!("已清理 {cleaned} 个残留 .part/.ytdl 临时文件"));
        }
        return Err(YtdlpFailure {
            message: format_ytdlp_failure(status.code(), &stderr_lines, &stdout_tail, rules),
            raw_stderr: stderr_lines.join("\n"),
            raw_stdout: stdout_tail.join("\n"),
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hz_sdk::TempDirGuard;

    fn to_strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn builds_video_and_audio_ytdlp_args() {
        let v_args = to_strings(build_ytdlp_args(
            "https://www.bilibili.com/video/BV1xx",
            Quality::P1080,
            Container::Mkv,
            true,
            Some(Path::new("C:\\cookies.txt")),
            Some(Path::new("C:\\bin\\ffmpeg.exe")),
            Some(Path::new("C:\\plugins")),
            Some(Path::new("C:\\bin\\deno.exe")),
            true,
            Path::new("C:\\tmp"),
            None,
        ));
        assert!(v_args
            .windows(2)
            .any(|w| w == ["--merge-output-format", "mkv"]));
        assert!(v_args.iter().any(|a| a == "--no-playlist"));
        assert!(v_args.windows(2).any(|w| w == ["--plugin-dirs", "C:\\plugins"]));
        assert!(v_args
            .windows(2)
            .any(|w| w == ["--js-runtimes", "deno:C:\\bin\\deno.exe"]));
        assert!(v_args.windows(2).any(|w| w == ["--proxy", ""]));
        assert!(v_args.iter().any(|a| a.contains("height<=1080")));
        assert!(v_args.iter().any(|a| a == "--embed-subs"));
        assert!(v_args
            .windows(2)
            .any(|w| w == ["--sub-langs", "all,-danmaku"]));
        assert!(v_args.windows(2).any(|w| w == ["--cookies", "C:\\cookies.txt"]));
        assert!(v_args.windows(2).any(|w| w == ["--ffmpeg-location", "C:\\bin"]));

        let a_args = to_strings(build_ytdlp_args(
            "https://www.youtube.com/watch?v=abc",
            Quality::AudioMp3,
            Container::Mp4,
            true, // ignored for audio-only
            None,
            None,
            None,
            None,
            false,
            Path::new("C:\\tmp"),
            None,
        ));
        assert!(a_args.windows(2).any(|w| w == ["--audio-format", "mp3"]));
        assert!(!a_args.iter().any(|a| a == "--embed-subs"));
        assert!(!a_args.iter().any(|a| a == "--plugin-dirs"));
        assert!(!a_args.iter().any(|a| a == "--js-runtimes"));
        assert!(!a_args.iter().any(|a| a == "--proxy"));
        assert!(a_args.windows(2).any(|w| w == ["--sleep-requests", "1"]));
        assert!(!v_args.windows(2).any(|w| w == ["--sleep-requests", "1"]));
    }

    #[test]
    fn youtube_url_detection_and_cookies_fallback_work() {
        assert!(is_youtube_url("https://www.youtube.com/watch?v=abc"));
        assert!(is_youtube_url("https://youtu.be/dQw4w9WgXcQ"));
        assert!(is_youtube_url("https://music.youtube.com/watch?v=xyz"));
        assert!(!is_youtube_url("https://www.bilibili.com/video/BV1xx"));
        assert!(!is_youtube_url("https://v.douyin.com/iRNBhojb/"));

        let tmp = TempDirGuard::new("vd-cookies").expect("tempdir");
        let default_file = tmp.path().join("cookies.txt");
        let explicit_file = tmp.path().join("custom.txt");
        fs::write(&default_file, b"# Netscape HTTP Cookie File\n").unwrap();
        fs::write(&explicit_file, b"# Netscape HTTP Cookie File\n").unwrap();

        // Explicit wins over default.
        let res = resolve_cookies_file(
            &explicit_file.to_string_lossy(),
            Some(default_file.clone()),
        )
        .expect("explicit ok");
        assert_eq!(res, Some((explicit_file, false)));

        // Empty falls back to default.
        let res = resolve_cookies_file("   ", Some(default_file.clone())).expect("default ok");
        assert_eq!(res, Some((default_file.clone(), true)));

        // Missing explicit returns error even when default exists.
        assert!(resolve_cookies_file(
            &tmp.path().join("missing.txt").to_string_lossy(),
            Some(default_file),
        )
        .is_err());

        // Neither provided returns None.
        assert_eq!(resolve_cookies_file("", None).expect("none ok"), None);
    }

    #[test]
    fn platform_rules_identify_cn_direct_and_global_domains() {
        let rules: PlatformRules =
            serde_json::from_str(EMBEDDED_PLATFORM_RULES).expect("valid embedded rules");
        assert!(is_cn_direct_url("https://v.douyin.com/iRNBhojb/", &rules));
        assert!(is_cn_direct_url("http://xhslink.com/a/AbCdEf", &rules));
        assert!(is_cn_direct_url("https://b23.tv/AbCdEf1", &rules));
        assert!(is_cn_direct_url("https://v.kuaishou.com/xyz123", &rules));
        assert!(!is_cn_direct_url("https://www.youtube.com/watch?v=abc", &rules));

        assert_eq!(
            identify_platform("https://v.douyin.com/iRNBhojb/", &rules)
                .map(|p| p.name.as_str()),
            Some("抖音")
        );
        assert_eq!(
            identify_platform("https://www.youtube.com/watch?v=abc", &rules)
                .map(|p| p.scope.as_str()),
            Some("global")
        );
    }

    #[test]
    fn parses_custom_and_standard_progress_lines() {
        let custom = parse_progress_line("[HZ-PROG]  45.2%|3.21MiB/s|00:12").expect("custom");
        assert!((custom.percent - 45.2).abs() < 0.01);
        assert_eq!(custom.speed, "3.21MiB/s");
        assert_eq!(custom.eta, "00:12");

        let std_line =
            parse_progress_line("[download]  78.5% of ~  20.00MiB at  2.50MiB/s ETA 00:02")
                .expect("std");
        assert!((std_line.percent - 78.5).abs() < 0.01);
    }

    #[test]
    fn cleanup_part_files_removes_only_temp_fragments() {
        let tmp = TempDirGuard::new("vd-clean").expect("tempdir");
        fs::write(tmp.path().join("video.mp4.part"), b"p1").unwrap();
        fs::write(tmp.path().join("video.f137.mp4.part-Frag3"), b"p2").unwrap();
        fs::write(tmp.path().join("video.mp4.ytdl"), b"y").unwrap();
        fs::write(tmp.path().join("video.mp4"), b"done").unwrap();

        let removed = cleanup_part_files(tmp.path());
        assert_eq!(removed, 3);
        assert!(tmp.path().join("video.mp4").is_file());
    }

    #[test]
    fn summarize_ytdlp_error_prefers_trailing_error_lines() {
        let stderr = vec![
            "WARNING: some warning".to_string(),
            "ERROR: [BiliBili] 无法解析链接".to_string(),
        ];
        assert_eq!(
            summarize_ytdlp_error(&stderr, &[]),
            "ERROR: [BiliBili] 无法解析链接"
        );
        assert_eq!(
            summarize_ytdlp_error(&[], &["fallback line".to_string()]),
            "fallback line"
        );
    }

    #[test]
    fn detect_unsupported_platform_blocks_wechat_channels_urls_and_share_text() {
        assert_eq!(
            detect_unsupported_platform(
                "https://channels.weixin.qq.com/web/pages/feed?oid=123",
                Some("https://channels.weixin.qq.com/web/pages/feed?oid=123")
            ),
            Some(WECHAT_CHANNELS_ERROR)
        );
        assert_eq!(
            detect_unsupported_platform(
                "https://finder.video.qq.com/251/20302/stodownload?encfilekey=abc",
                Some("https://finder.video.qq.com/251/20302/stodownload?encfilekey=abc")
            ),
            Some(WECHAT_CHANNELS_ERROR)
        );
        assert_eq!(
            detect_unsupported_platform("打开微信看 weixin://dl/finder", Some("weixin://dl/finder")),
            Some(WECHAT_CHANNELS_ERROR)
        );
        assert_eq!(
            detect_unsupported_platform("我在微信视频号看到一个不错的视频", None),
            Some(WECHAT_CHANNELS_ERROR)
        );
        assert_eq!(
            detect_unsupported_platform(
                "【视频号剪辑技巧】 https://b23.tv/AbCdEf1",
                Some("https://b23.tv/AbCdEf1")
            ),
            None
        );
        assert_eq!(
            detect_unsupported_platform(
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
            ),
            None
        );
    }

    #[test]
    fn format_ytdlp_failure_translates_unsupported_url() {
        let rules: PlatformRules =
            serde_json::from_str(EMBEDDED_PLATFORM_RULES).expect("valid embedded rules");
        let stderr = vec!["ERROR: Unsupported URL: https://example.com/private".to_string()];
        let msg = format_ytdlp_failure(Some(1), &stderr, &[], &rules);
        assert!(msg.starts_with("当前链接所属平台暂不受支持，或该页面无公开直链"));
        assert!(msg.contains("Unsupported URL: https://example.com/private"));

        let cookie_err = vec!["ERROR: [Douyin] Fresh cookies (not necessarily logged in) are needed".to_string()];
        let cookie_msg = format_ytdlp_failure(Some(1), &cookie_err, &[], &rules);
        assert!(cookie_msg.contains("Cookies"));
    }

    #[test]
    fn sniff_trigger_and_args_work_cleanly() {
        assert!(should_trigger_browser_sniff(
            "ERROR: Unsupported URL: https://api.xiaoheihe.cn/share/123",
            ""
        ));
        assert!(should_trigger_browser_sniff(
            "ERROR: [XiaoHongShu] 123: No video formats found!",
            ""
        ));
        assert!(!should_trigger_browser_sniff(
            "ERROR: HTTP Error 403: Forbidden",
            ""
        ));

        let title = sanitize_filename_title("测试:标题/带*非法?字符  视频").expect("title");
        assert!(!title.contains(':'));
        assert!(!title.contains('/'));
        assert!(!title.contains('*'));
        assert!(!title.contains('?'));

        let sniff_opts = SniffDownloadOptions {
            referer: Some("https://example.com/post/1".to_string()),
            user_agent: Some("CustomUA/1.0".to_string()),
            cookie_header: Some("sid=abc".to_string()),
            custom_title: Some("小黑盒:精彩视频".to_string()),
        };
        let args = to_strings(build_ytdlp_args(
            "https://cdn.example.com/live/master.m3u8",
            Quality::Best,
            Container::Mp4,
            false,
            None,
            None,
            None,
            None,
            false,
            Path::new("C:\\tmp"),
            Some(&sniff_opts),
        ));
        assert!(args
            .windows(2)
            .any(|w| w == ["--referer", "https://example.com/post/1"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--user-agent", "CustomUA/1.0"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--add-headers", "Cookie:sid=abc"]));
        assert!(args
            .iter()
            .any(|a| a.contains("小黑盒_精彩视频.%(ext)s")));

        // Explicit cookies_file suppresses duplicate Cookie header
        let args_with_file = to_strings(build_ytdlp_args(
            "https://cdn.example.com/live/master.m3u8",
            Quality::Best,
            Container::Mp4,
            false,
            Some(Path::new("C:\\sniff-cookies.txt")),
            None,
            None,
            None,
            false,
            Path::new("C:\\tmp"),
            Some(&sniff_opts),
        ));
        assert!(args_with_file
            .windows(2)
            .any(|w| w == ["--cookies", "C:\\sniff-cookies.txt"]));
        assert!(!args_with_file.iter().any(|a| a == "--add-headers"));
    }
}
