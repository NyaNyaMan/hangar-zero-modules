use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use hz_sdk::{emit_log, new_hidden_command, new_ytdlp_command};
use serde_json::Value;

use crate::detector::{
    parse_ffmpeg_out_time_us, parse_ffmpeg_probe, parse_ytdlp_progress_percent,
};

pub fn probe_ytdlp_metadata(
    ytdlp: &Path,
    url: &str,
    cookies_file: Option<&Path>,
) -> Result<Value, String> {
    let mut cmd = new_ytdlp_command(ytdlp);
    cmd.args(["-J", "--no-download"]);
    if let Some(cookies) = cookies_file {
        cmd.arg("--cookies").arg(cookies);
    }
    cmd.arg(url);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let output = cmd
        .output()
        .map_err(|e| format!("无法启动 yt-dlp ({}): {e}", ytdlp.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "yt-dlp 元数据探测失败（exit {:?}）: {}",
            output.status.code(),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str::<Value>(stdout.trim())
        .map_err(|e| format!("解析 yt-dlp -J JSON 输出失败: {e}"))
}

pub fn probe_local_video(ffmpeg: &Path, video_path: &Path) -> (Option<f64>, bool) {
    let mut cmd = new_hidden_command(ffmpeg);
    cmd.arg("-hide_banner").arg("-i").arg(video_path);
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());

    let Ok(output) = cmd.output() else {
        return (None, false);
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_ffmpeg_probe(&stderr)
}

pub fn download_ytdlp_entry<F>(
    ytdlp: &Path,
    ffmpeg: Option<&Path>,
    url: &str,
    entry_index: usize,
    total_entries: usize,
    cookies_file: Option<&Path>,
    dest_dir: &Path,
    on_progress: F,
) -> Result<PathBuf, String>
where
    F: Fn(f64),
{
    let sub_dir = dest_dir.join(format!("item_{entry_index}"));
    fs::create_dir_all(&sub_dir).map_err(|e| format!("创建临时下载目录失败: {e}"))?;

    let output_tmpl = sub_dir.join("media.%(ext)s");
    let mut cmd = new_ytdlp_command(ytdlp);
    cmd.arg("--newline");
    if total_entries > 1 {
        cmd.arg("--playlist-items").arg(entry_index.to_string());
    }
    if let Some(cookies) = cookies_file {
        cmd.arg("--cookies").arg(cookies);
    }
    if let Some(ff) = ffmpeg.and_then(|p| p.parent()) {
        cmd.arg("--ffmpeg-location").arg(ff);
    }
    cmd.args([
        "-f",
        "bv*[ext=mp4]+ba[ext=m4a]/b[ext=mp4]/bv*+ba/b",
        "--merge-output-format",
        "mp4",
        "-o",
    ]);
    cmd.arg(&output_tmpl);
    cmd.arg(url);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 yt-dlp 下载失败: {e}"))?;

    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line_res in reader.lines() {
            if let Ok(line) = line_res {
                if let Some(pct) = parse_ytdlp_progress_percent(&line) {
                    on_progress(pct);
                } else if !line.trim().is_empty() {
                    emit_log("info", &format!("[yt-dlp] {line}"));
                }
            }
        }
    }

    let stderr_text = if let Some(stderr) = child.stderr.take() {
        let mut collected = String::new();
        for line_res in BufReader::new(stderr).lines() {
            if let Ok(line) = line_res {
                if !line.trim().is_empty() {
                    collected.push_str(&line);
                    collected.push('\n');
                }
            }
        }
        collected
    } else {
        String::new()
    };

    let status = child
        .wait()
        .map_err(|e| format!("等待 yt-dlp 进程失败: {e}"))?;
    if !status.success() {
        return Err(format!(
            "yt-dlp 下载条目 #{entry_index} 失败（exit {:?}）: {}",
            status.code(),
            stderr_text.trim()
        ));
    }

    let downloaded = fs::read_dir(&sub_dir)
        .map_err(|e| format!("读取下载目录失败: {e}"))?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .find(|p| p.is_file())
        .ok_or_else(|| format!("yt-dlp 执行成功但未在临时目录找到条目 #{entry_index} 文件"))?;

    Ok(downloaded)
}

pub fn convert_video_to_gif<F>(
    ffmpeg: &Path,
    input_path: &Path,
    output_gif: &Path,
    fps: u32,
    max_width: u32,
    temp_dir: &Path,
    duration_hint: Option<f64>,
    on_progress: F,
) -> Result<(), String>
where
    F: Fn(f64),
{
    let palette_path = temp_dir.join("palette.png");
    let vf = format!("fps={fps},scale='min({max_width},iw)':-1:flags=lanczos");

    // Pass 1: generate optimized palette.
    emit_log(
        "info",
        &format!("FFmpeg Pass 1/2：生成调色板（fps={fps}, max_width={max_width}）"),
    );
    let mut pass1 = new_hidden_command(ffmpeg);
    pass1
        .args(["-y", "-v", "warning", "-i"])
        .arg(input_path)
        .args(["-vf", &format!("{vf},palettegen=stats_mode=diff")])
        .arg(&palette_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let p1_out = pass1
        .output()
        .map_err(|e| format!("启动 FFmpeg Pass 1 失败: {e}"))?;
    if !p1_out.status.success() {
        let stderr = String::from_utf8_lossy(&p1_out.stderr);
        return Err(format!("FFmpeg 调色板生成失败: {}", stderr.trim()));
    }
    on_progress(35.0);

    // Pass 2: render GIF with Bayer dithering and stream progress via pipe:1.
    emit_log("info", "FFmpeg Pass 2/2：合成高质量 GIF");
    let lavfi = format!("{vf} [x]; [x][1:v] paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle");
    let mut pass2 = new_hidden_command(ffmpeg);
    pass2
        .args(["-y", "-v", "warning", "-progress", "pipe:1", "-i"])
        .arg(input_path)
        .arg("-i")
        .arg(&palette_path)
        .args(["-lavfi", &lavfi, "-loop", "0"])
        .arg(output_gif)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = pass2
        .spawn()
        .map_err(|e| format!("启动 FFmpeg Pass 2 失败: {e}"))?;

    if let Some(stdout) = child.stdout.take() {
        for line_res in BufReader::new(stdout).lines() {
            if let Ok(line) = line_res {
                if let Some(sec) = parse_ffmpeg_out_time_us(&line) {
                    if let Some(total) = duration_hint.filter(|d| *d > 0.05) {
                        let ratio = (sec / total).clamp(0.0, 1.0);
                        on_progress(35.0 + ratio * 65.0);
                    }
                } else if line.trim() == "progress=end" {
                    on_progress(100.0);
                }
            }
        }
    }

    let stderr_text = if let Some(stderr) = child.stderr.take() {
        let mut s = String::new();
        for l in BufReader::new(stderr).lines().flatten() {
            s.push_str(&l);
            s.push('\n');
        }
        s
    } else {
        String::new()
    };

    let status = child
        .wait()
        .map_err(|e| format!("等待 FFmpeg Pass 2 失败: {e}"))?;
    let _ = fs::remove_file(&palette_path);

    if !status.success() {
        return Err(format!("FFmpeg GIF 合成失败: {}", stderr_text.trim()));
    }

    Ok(())
}

pub fn save_mp4_lossless(
    ffmpeg: Option<&Path>,
    input_path: &Path,
    output_mp4: &Path,
) -> Result<(), String> {
    if let Some(parent) = output_mp4.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建保存目录失败: {e}"))?;
    }

    let ext = input_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ext == "mp4" {
        fs::copy(input_path, output_mp4)
            .map_err(|e| format!("复制 MP4 文件失败: {e}"))?;
        return Ok(());
    }

    // Attempt lossless remux into MP4 container without re-encoding.
    if let Some(ff) = ffmpeg {
        let mut cmd = new_hidden_command(ff);
        cmd.args(["-y", "-v", "warning", "-i"])
            .arg(input_path)
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(output_mp4)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        if let Ok(out) = cmd.output() {
            if out.status.success() {
                return Ok(());
            }
            emit_log(
                "warn",
                &format!(
                    "无损封装为 MP4 未成功，回退为原文件复制: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            );
        }
    }

    let fallback_ext = if ext.is_empty() { "mp4" } else { ext.as_str() };
    let fallback_path = output_mp4.with_extension(fallback_ext);
    fs::copy(input_path, &fallback_path)
        .map_err(|e| format!("保存原始视频失败: {e}"))?;
    Ok(())
}

pub fn sanitize_filename_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "twitter_media".to_string()
    } else if trimmed.len() > 64 {
        trimmed[..64].to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn unique_output_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let base = sanitize_filename_stem(stem);
    let candidate = dir.join(format!("{base}.{ext}"));
    if !candidate.exists() {
        return candidate;
    }
    for n in 1..1000 {
        let next = dir.join(format!("{base}_{n}.{ext}"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{base}_{}.{ext}", std::process::id()))
}
