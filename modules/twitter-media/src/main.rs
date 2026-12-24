mod detector;
mod media;

use std::fs;
use std::path::{Path, PathBuf};

use hz_sdk::{
    emit_done, emit_error, emit_log, emit_progress, extract_url, load_params, proxy_summary,
    resolve_ffmpeg, resolve_ytdlp, TempDirGuard,
};
use serde::Deserialize;

use crate::detector::{
    decide_action, parse_ytdlp_metadata, MediaKind, OutputMode, TargetAction,
};
use crate::media::{
    convert_video_to_gif, download_ytdlp_entry, probe_local_video, probe_ytdlp_metadata,
    save_mp4_lossless, unique_output_path,
};

#[derive(Debug, Deserialize)]
struct TwitterMediaParams {
    #[serde(default)]
    url: String,
    #[serde(default)]
    local_file: String,
    #[serde(default = "default_output_mode")]
    output_mode: String,
    #[serde(default = "default_fps")]
    fps: serde_json::Value,
    #[serde(default = "default_max_width")]
    max_width: u32,
    #[serde(default)]
    output_dir: String,
    #[serde(default)]
    cookies_file: String,
}

fn default_output_mode() -> String {
    "auto".to_string()
}

fn default_fps() -> serde_json::Value {
    serde_json::json!("24")
}

fn default_max_width() -> u32 {
    480
}

fn parse_fps(val: &serde_json::Value) -> u32 {
    if let Some(n) = val.as_u64() {
        return (n as u32).clamp(1, 60);
    }
    if let Some(s) = val.as_str() {
        if let Ok(n) = s.trim().parse::<u32>() {
            return n.clamp(1, 60);
        }
    }
    24
}

fn default_downloads_dir() -> PathBuf {
    #[cfg(windows)]
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(profile).join("Downloads");
        if p.is_dir() {
            return p;
        }
    }
    std::env::temp_dir()
}

fn run() -> Result<(), (String, String)> {
    let params: TwitterMediaParams =
        load_params().map_err(|e| ("INVALID_PARAMS".to_string(), e))?;

    let output_mode = OutputMode::parse(&params.output_mode)
        .map_err(|e| ("INVALID_PARAMS".to_string(), e))?;
    let fps = parse_fps(&params.fps);
    let max_width = params.max_width.clamp(160, 1920);

    let local_file = params.local_file.trim();
    let tweet_url = params.url.trim();

    if local_file.is_empty() && tweet_url.is_empty() {
        return Err((
            "MISSING_INPUT".to_string(),
            "请填写推文链接（url）或选择一个本地视频文件（local_file）".to_string(),
        ));
    }

    let cookies_path = {
        let trimmed = params.cookies_file.trim();
        if trimmed.is_empty() {
            None
        } else {
            let p = PathBuf::from(trimmed);
            if !p.is_file() {
                return Err((
                    "MISSING_COOKIES".to_string(),
                    format!("指定的 cookies.txt 文件不存在: {trimmed}"),
                ));
            }
            Some(p)
        }
    };

    let temp = TempDirGuard::new("twitter-media")
        .map_err(|e| ("IO_ERROR".to_string(), e))?;

    // Mode 2: Local video file (offline path).
    if !local_file.is_empty() {
        let src_path = Path::new(local_file);
        if !src_path.is_file() {
            return Err((
                "MISSING_INPUT".to_string(),
                format!("本地视频文件不存在: {local_file}"),
            ));
        }

        let ffmpeg = resolve_ffmpeg().ok_or_else(|| {
            (
                "MISSING_RUNTIME".to_string(),
                "未找到 ffmpeg.exe，请在「设置 → 运行环境管理」中安装或手动绑定".to_string(),
            )
        })?;

        let out_dir = if !params.output_dir.trim().is_empty() {
            PathBuf::from(params.output_dir.trim())
        } else {
            src_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(default_downloads_dir)
        };
        fs::create_dir_all(&out_dir)
            .map_err(|e| ("IO_ERROR".to_string(), format!("创建输出目录失败: {e}")))?;

        let (duration, has_audio) = probe_local_video(&ffmpeg, src_path);
        let kind = if has_audio {
            MediaKind::NormalVideo
        } else {
            MediaKind::TwitterGif
        };
        let action = decide_action(kind, output_mode);

        emit_log(
            "info",
            &format!(
                "本地模式识别为 {}（audio={}），将{}",
                kind.label(),
                if has_audio { "present" } else { "none" },
                action.label()
            ),
        );
        emit_progress(5.0, "preparing", "准备处理本地视频文件");

        let stem = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("local_media");

        let out_path = match action {
            TargetAction::ConvertToGif => {
                let target = unique_output_path(&out_dir, stem, "gif");
                convert_video_to_gif(
                    &ffmpeg,
                    src_path,
                    &target,
                    fps,
                    max_width,
                    temp.path(),
                    duration,
                    |pct| {
                        emit_progress(
                            5.0 + pct * 0.93,
                            "converting",
                            "正在执行 FFmpeg 两遍调色板 GIF 转换",
                        );
                    },
                )
                .map_err(|e| ("FFMPEG_ERROR".to_string(), e))?;
                target
            }
            TargetAction::SaveMp4 => {
                let target = unique_output_path(&out_dir, stem, "mp4");
                save_mp4_lossless(Some(&ffmpeg), src_path, &target)
                    .map_err(|e| ("SAVE_ERROR".to_string(), e))?;
                target
            }
        };

        let out_str = out_path.to_string_lossy().to_string();
        emit_progress(100.0, "completed", "本地媒体处理完成");
        emit_done(
            &format!("已生成 {}", out_path.display()),
            Some(&out_str),
            &[out_str.clone()],
        );
        return Ok(());
    }

    // Mode 1: Online Tweet URL via yt-dlp -J metadata probe + smart routing.
    let extracted_url = extract_url(tweet_url).ok_or_else(|| {
        (
            "INVALID_URL".to_string(),
            format!("未能从输入内容中提取有效的 http(s):// 链接: {tweet_url}"),
        )
    })?;
    if extracted_url != tweet_url {
        emit_log("info", &format!("已从分享文本自动提取链接: {extracted_url}"));
    }
    let tweet_url = extracted_url.as_str();

    let ytdlp = resolve_ytdlp().ok_or_else(|| {
        (
            "MISSING_RUNTIME".to_string(),
            "未找到 yt-dlp.exe，请在「设置 → 运行环境管理」中安装或手动绑定".to_string(),
        )
    })?;
    let ffmpeg = resolve_ffmpeg();

    let out_dir = if !params.output_dir.trim().is_empty() {
        PathBuf::from(params.output_dir.trim())
    } else {
        default_downloads_dir()
    };
    fs::create_dir_all(&out_dir)
        .map_err(|e| ("IO_ERROR".to_string(), format!("创建输出目录失败: {e}")))?;

    emit_log("info", &format!("代理环境: {}", proxy_summary()));
    if let Some(ref c) = cookies_path {
        emit_log("info", &format!("已启用 Cookies 文件: {}", c.display()));
    }
    emit_progress(3.0, "probing", "正在调用 yt-dlp -J 探测推文媒体信息");

    let metadata = probe_ytdlp_metadata(&ytdlp, tweet_url, cookies_path.as_deref())
        .map_err(|e| ("YTDLP_PROBE_ERROR".to_string(), e))?;

    let items = parse_ytdlp_metadata(&metadata);
    let total = items.len();
    emit_log("info", &format!("共探测到 {total} 个媒体条目"));

    let mut outputs = Vec::new();

    for (idx, item) in items.iter().enumerate() {
        let action = decide_action(item.kind, output_mode);
        emit_log(
            "info",
            &format!(
                "条目 #{} 识别为 {}（{}），将{}",
                item.index,
                item.kind.label(),
                item.reason,
                action.label()
            ),
        );

        let slot_start = 5.0 + (idx as f64 / total as f64) * 93.0;
        let slot_span = 93.0 / total as f64;

        let downloaded = download_ytdlp_entry(
            &ytdlp,
            ffmpeg.as_deref(),
            tweet_url,
            item.index,
            total,
            cookies_path.as_deref(),
            temp.path(),
            |dl_pct| {
                let weight = if action == TargetAction::ConvertToGif {
                    0.45
                } else {
                    0.9
                };
                emit_progress(
                    slot_start + (dl_pct / 100.0) * slot_span * weight,
                    "downloading",
                    &format!("正在下载条目 #{}/{total}", item.index),
                );
            },
        )
        .map_err(|e| ("YTDLP_DOWNLOAD_ERROR".to_string(), e))?;

        let stem = if total > 1 {
            format!("{}_{}", item.id, item.index)
        } else {
            item.id.clone()
        };

        let out_path = match action {
            TargetAction::ConvertToGif => {
                let ff = ffmpeg.as_ref().ok_or_else(|| {
                    (
                        "MISSING_RUNTIME".to_string(),
                        "转换为 GIF 需要 ffmpeg.exe，请在「设置 → 运行环境管理」中安装或手动绑定"
                            .to_string(),
                    )
                })?;
                let (probed_dur, _) = probe_local_video(ff, &downloaded);
                let dur = item.duration_secs.or(probed_dur);
                let target = unique_output_path(&out_dir, &stem, "gif");
                convert_video_to_gif(
                    ff,
                    &downloaded,
                    &target,
                    fps,
                    max_width,
                    temp.path(),
                    dur,
                    |gif_pct| {
                        emit_progress(
                            slot_start + slot_span * (0.45 + (gif_pct / 100.0) * 0.55),
                            "converting",
                            &format!("正在将条目 #{}/{total} 转换为高质量 GIF", item.index),
                        );
                    },
                )
                .map_err(|e| ("FFMPEG_ERROR".to_string(), e))?;
                target
            }
            TargetAction::SaveMp4 => {
                let target = unique_output_path(&out_dir, &stem, "mp4");
                save_mp4_lossless(ffmpeg.as_deref(), &downloaded, &target)
                    .map_err(|e| ("SAVE_ERROR".to_string(), e))?;
                emit_progress(
                    slot_start + slot_span,
                    "saving",
                    &format!("条目 #{}/{total} MP4 已保存", item.index),
                );
                target
            }
        };

        let out_str = out_path.to_string_lossy().to_string();
        emit_log("info", &format!("条目 #{} 输出完成: {out_str}", item.index));
        outputs.push(out_str);
    }

    emit_progress(100.0, "completed", "全部媒体处理完成");
    emit_done(
        &format!("已完成 {} 个媒体条目的保存/转换", outputs.len()),
        outputs.first().map(String::as_str),
        &outputs,
    );
    Ok(())
}

fn main() {
    if let Err((code, msg)) = run() {
        emit_error(&code, &msg);
        std::process::exit(1);
    }
}
