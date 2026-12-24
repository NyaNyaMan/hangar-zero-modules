mod downloader;

use std::fs;
use std::path::PathBuf;

use hz_sdk::{
    default_downloads_dir, emit_done, emit_error, emit_log, emit_progress, extract_url,
    load_params, proxy_summary, resolve_ffmpeg, resolve_ytdlp, TempDirGuard,
};
use serde::Deserialize;

use crate::downloader::{
    cleanup_part_files, detect_unsupported_platform, move_staging_outputs, run_ytdlp_download,
    Container, Quality,
};

#[derive(Debug, Deserialize)]
struct VideoDownloadParams {
    #[serde(default)]
    url: String,
    #[serde(default = "default_quality")]
    quality: String,
    #[serde(default = "default_container")]
    container: String,
    #[serde(default)]
    download_subtitles: bool,
    #[serde(default)]
    cookies_file: String,
    #[serde(default)]
    output_dir: String,
}

fn default_quality() -> String {
    "best".to_string()
}

fn default_container() -> String {
    "mp4".to_string()
}

fn run() -> Result<(), (String, String)> {
    let params: VideoDownloadParams =
        load_params().map_err(|e| ("INVALID_PARAMS".to_string(), e))?;

    let raw_url = params.url.trim();
    if raw_url.is_empty() {
        return Err((
            "MISSING_INPUT".to_string(),
            "请填写待下载的视频链接（url）".to_string(),
        ));
    }
    let extracted_opt = extract_url(raw_url);
    if let Some(msg) = detect_unsupported_platform(raw_url, extracted_opt.as_deref()) {
        return Err(("UNSUPPORTED_PLATFORM".to_string(), msg.to_string()));
    }
    let extracted_url = extracted_opt.ok_or_else(|| {
        (
            "INVALID_URL".to_string(),
            format!("未能从输入内容中提取有效的 http(s):// 链接: {raw_url}"),
        )
    })?;
    if extracted_url != raw_url {
        emit_log("info", &format!("已从分享文本自动提取链接: {extracted_url}"));
    }
    let url = extracted_url.as_str();

    let quality = Quality::parse(&params.quality)
        .map_err(|e| ("INVALID_PARAMS".to_string(), e))?;
    let container = Container::parse(&params.container)
        .map_err(|e| ("INVALID_PARAMS".to_string(), e))?;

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

    let ytdlp = resolve_ytdlp().ok_or_else(|| {
        (
            "MISSING_RUNTIME".to_string(),
            "未找到 yt-dlp.exe，请在「设置 → 运行环境管理」中安装或手动绑定".to_string(),
        )
    })?;
    let ffmpeg = resolve_ffmpeg();

    let output_dir = if !params.output_dir.trim().is_empty() {
        PathBuf::from(params.output_dir.trim())
    } else {
        default_downloads_dir()
    };
    fs::create_dir_all(&output_dir)
        .map_err(|e| ("IO_ERROR".to_string(), format!("创建保存目录失败: {e}")))?;

    // Download into an isolated staging directory so hard-kill cancellation never
    // leaves `.part` fragments inside the user's output directory.
    let staging = TempDirGuard::new("video-download")
        .map_err(|e| ("IO_ERROR".to_string(), e))?;

    emit_log("info", &format!("代理环境: {}", proxy_summary()));
    if let Some(ref c) = cookies_path {
        emit_log("info", &format!("已启用 Cookies 文件: {}", c.display()));
    }
    if quality.is_audio_only() && ffmpeg.is_none() {
        return Err((
            "MISSING_RUNTIME".to_string(),
            "提取 MP3 / M4A 音频需要 ffmpeg.exe，请在「设置 → 运行环境管理」中安装".to_string(),
        ));
    }

    emit_progress(2.0, "starting", "正在启动 yt-dlp 下载任务");

    let dl_res = run_ytdlp_download(
        &ytdlp,
        ffmpeg.as_deref(),
        url,
        quality,
        container,
        params.download_subtitles,
        cookies_path.as_deref(),
        staging.path(),
        |snap| {
            let mut parts = vec![format!("下载中 {:.1}%", snap.percent)];
            if !snap.speed.is_empty() && snap.speed != "Unknown" {
                parts.push(snap.speed.clone());
            }
            if !snap.eta.is_empty() && snap.eta != "Unknown" {
                parts.push(format!("剩余 {}", snap.eta));
            }
            emit_progress(
                (snap.percent * 0.95).clamp(0.0, 95.0),
                "downloading",
                &parts.join(" · "),
            );
        },
    );

    if let Err(err) = dl_res {
        let _ = cleanup_part_files(staging.path());
        return Err(("YTDLP_ERROR".to_string(), err));
    }

    emit_progress(97.0, "finalizing", "正在移动成品文件至保存目录");
    let outputs = move_staging_outputs(staging.path(), &output_dir)
        .map_err(|e| ("IO_ERROR".to_string(), e))?;

    if outputs.is_empty() {
        return Err((
            "NO_OUTPUT".to_string(),
            "yt-dlp 执行成功但未生成任何输出文件".to_string(),
        ));
    }

    for out in &outputs {
        emit_log("info", &format!("已保存: {out}"));
    }

    emit_progress(100.0, "completed", "视频下载完成");
    emit_done(
        &format!("已完成下载（共 {} 个文件）", outputs.len()),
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
