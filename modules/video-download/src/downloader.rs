use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;

use hz_sdk::{emit_log, new_ytdlp_command, unique_output_path};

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

pub fn build_ytdlp_args(
    url: &str,
    quality: Quality,
    container: Container,
    download_subtitles: bool,
    cookies_file: Option<&Path>,
    ffmpeg: Option<&Path>,
    staging_dir: &Path,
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

    if let Some(ff_dir) = ffmpeg.and_then(|p| p.parent()) {
        args.push("--ffmpeg-location".into());
        args.push(ff_dir.as_os_str().to_os_string());
    }
    if let Some(cookies) = cookies_file {
        args.push("--cookies".into());
        args.push(cookies.as_os_str().to_os_string());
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

    let tmpl = staging_dir.join("%(title).80B [%(id)s].%(ext)s");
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
) -> String {
    let code = exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let detail = summarize_ytdlp_error(stderr_lines, stdout_lines);
    let is_unsupported_url = stderr_lines
        .iter()
        .any(|l| l.to_ascii_lowercase().contains("unsupported url"))
        || detail.to_ascii_lowercase().contains("unsupported url");

    if is_unsupported_url {
        if detail.is_empty() {
            format!("当前链接所属平台暂不受支持，或该页面无公开直链（yt-dlp exit {code}）")
        } else {
            format!(
                "当前链接所属平台暂不受支持，或该页面无公开直链（yt-dlp exit {code}: {detail}）"
            )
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
    url: &str,
    quality: Quality,
    container: Container,
    download_subtitles: bool,
    cookies_file: Option<&Path>,
    staging_dir: &Path,
    on_progress: F,
) -> Result<(), String>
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
        staging_dir,
    );

    let mut cmd = new_ytdlp_command(ytdlp);
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 yt-dlp 失败 ({}): {e}", ytdlp.display()))?;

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

    let status = child
        .wait()
        .map_err(|e| format!("等待 yt-dlp 进程失败: {e}"))?;
    let stderr_lines = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if !status.success() {
        let cleaned = cleanup_part_files(staging_dir);
        if cleaned > 0 {
            emit_log("info", &format!("已清理 {cleaned} 个残留 .part/.ytdl 临时文件"));
        }
        return Err(format_ytdlp_failure(
            status.code(),
            &stderr_lines,
            &stdout_tail,
        ));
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
            Path::new("C:\\tmp"),
        ));
        assert!(v_args
            .windows(2)
            .any(|w| w == ["--merge-output-format", "mkv"]));
        assert!(v_args.iter().any(|a| a == "--no-playlist"));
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
            Path::new("C:\\tmp"),
        ));
        assert!(a_args.windows(2).any(|w| w == ["--audio-format", "mp3"]));
        assert!(!a_args.iter().any(|a| a == "--embed-subs"));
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
        let stderr = vec!["ERROR: Unsupported URL: https://example.com/private".to_string()];
        let msg = format_ytdlp_failure(Some(1), &stderr, &[]);
        assert!(msg.starts_with("当前链接所属平台暂不受支持，或该页面无公开直链"));
        assert!(msg.contains("Unsupported URL: https://example.com/private"));
    }
}
