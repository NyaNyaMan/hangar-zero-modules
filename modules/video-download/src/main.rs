mod cdp_sniffer;
mod downloader;

use std::fs;
use std::path::PathBuf;

use hz_sdk::{
    default_downloads_dir, emit_done, emit_error, emit_log, emit_progress, extract_url,
    load_params, proxy_summary, resolve_deno, resolve_ffmpeg, resolve_ytdlp, TempDirGuard,
};
use serde::Deserialize;

use crate::downloader::{
    active_proxy_url, cleanup_part_files, detect_plugin_dir, detect_unsupported_platform,
    extract_url_host, has_active_proxy_env, identify_platform, is_cn_direct_url, is_youtube_url,
    load_platform_rules, move_staging_outputs, resolve_cookies_file, resolve_default_cookies_file,
    run_ytdlp_download, Container, Quality, SniffDownloadOptions,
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
    #[serde(default = "default_true")]
    enable_browser_sniff: bool,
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

fn default_true() -> bool {
    true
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

    let cookies_resolved = resolve_cookies_file(&params.cookies_file, resolve_default_cookies_file())
        .map_err(|e| ("MISSING_COOKIES".to_string(), e))?;
    let cookies_path = cookies_resolved.as_ref().map(|(p, _)| p.clone());

    let ytdlp = resolve_ytdlp().ok_or_else(|| {
        (
            "MISSING_RUNTIME".to_string(),
            "未找到 yt-dlp.exe，请在「设置 → 运行环境管理」中安装或手动绑定".to_string(),
        )
    })?;
    let ffmpeg = resolve_ffmpeg();
    let deno_path = resolve_deno();
    let rules = load_platform_rules();
    let plugin_dir = detect_plugin_dir();

    if let Some(info) = identify_platform(url, &rules) {
        emit_log("info", &format!("识别平台: {} ({})", info.name, info.scope));
    }

    let is_cn_direct = is_cn_direct_url(url, &rules);
    let active_proxy = has_active_proxy_env();
    let raw_proxy_url = active_proxy_url();
    let bypass_proxy = is_cn_direct && active_proxy.is_some();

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

    if bypass_proxy {
        let host = extract_url_host(url).unwrap_or_else(|| "cn-host".to_string());
        emit_log(
            "info",
            &format!(
                "检测到国内直连域名 ({host})，已自动绕过代理（原代理: {}）",
                active_proxy.as_deref().unwrap_or("-")
            ),
        );
    } else {
        emit_log("info", &format!("代理环境: {}", proxy_summary()));
    }

    if let Some(ref pdir) = plugin_dir {
        emit_log("info", &format!("已加载 yt-dlp 插件目录: {}", pdir.display()));
    } else {
        emit_log("info", "未检测到外部 yt-dlp 插件目录，回退原生提取器");
    }

    if let Some(ref deno) = deno_path {
        emit_log("info", &format!("已附加 Deno JS 运行时: {}", deno.display()));
    }

    if let Some((ref c, is_default)) = cookies_resolved {
        if is_default {
            emit_log(
                "info",
                &format!("已自动加载默认 Cookies 文件: {}", c.display()),
            );
        } else {
            emit_log("info", &format!("已启用 Cookies 文件: {}", c.display()));
        }
    }
    if is_youtube_url(url) {
        emit_log(
            "info",
            "检测到 YouTube 链接，已附加 --sleep-requests 1 降低请求频率",
        );
    }
    if quality.is_audio_only() && ffmpeg.is_none() {
        return Err((
            "MISSING_RUNTIME".to_string(),
            "提取 MP3 / M4A 音频需要 ffmpeg.exe，请在「设置 → 运行环境管理」中安装".to_string(),
        ));
    }

    emit_progress(2.0, "starting", "正在启动 yt-dlp 下载任务");

    let on_progress = |snap: downloader::ProgressSnapshot| {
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
    };

    let dl_res = run_ytdlp_download(
        &ytdlp,
        ffmpeg.as_deref(),
        plugin_dir.as_deref(),
        deno_path.as_deref(),
        bypass_proxy,
        &rules,
        url,
        quality,
        container,
        params.download_subtitles,
        cookies_path.as_deref(),
        staging.path(),
        None,
        on_progress,
    );

    if let Err(first_err) = dl_res {
        let _ = cleanup_part_files(staging.path());

        if !(params.enable_browser_sniff && first_err.should_trigger_browser_sniff()) {
            return Err(("YTDLP_ERROR".to_string(), first_err.message));
        }

        emit_progress(
            5.0,
            "sniffing",
            "yt-dlp 未识别该页面，正在启动本机浏览器无头嗅探媒体流...",
        );
        emit_log(
            "info",
            "检测到 Unsupported URL / No video formats found，触发本机 Edge/Chrome 无头嗅探兜底",
        );

        let sniff = match cdp_sniffer::sniff_media_stream(
            url,
            bypass_proxy,
            raw_proxy_url.as_deref(),
        ) {
            Ok(s) => s,
            Err(sniff_err) => {
                emit_log("warn", &format!("本机无头嗅探失败: {sniff_err}"));
                return Err((
                    "YTDLP_ERROR".to_string(),
                    format!("{}；本机浏览器嗅探兜底未捕获可用媒体流: {sniff_err}", first_err.message),
                ));
            }
        };

        emit_log(
            "info",
            &format!(
                "已触发本机无头嗅探并捕获媒体流（{}）: {}",
                sniff.kind_label, sniff.media_url
            ),
        );
        if !sniff.page_title.is_empty() {
            emit_log("info", &format!("嗅探页面标题: {}", sniff.page_title));
        }

        // Write sniffed cookies to an isolated temp directory (never inside `staging`,
        // because `move_staging_outputs` moves every non-.part file into `output_dir`).
        let mut _temp_cookies_guard: Option<TempDirGuard> = None;
        let effective_cookies_path: Option<PathBuf> = if cookies_path.is_some() {
            cookies_path.clone()
        } else if let Some(ref netscape) = sniff.netscape_cookies {
            match TempDirGuard::new("video-download-cookies") {
                Ok(guard) => {
                    let cookie_file = guard.path().join("cookies.txt");
                    if fs::write(&cookie_file, netscape.as_bytes()).is_ok() {
                        _temp_cookies_guard = Some(guard);
                        Some(cookie_file)
                    } else {
                        None
                    }
                }
                Err(_) => None,
            }
        } else {
            None
        };

        let sniff_opts = SniffDownloadOptions {
            referer: Some(sniff.referer),
            user_agent: (!sniff.user_agent.is_empty()).then_some(sniff.user_agent),
            cookie_header: sniff.cookie_header,
            custom_title: (!sniff.page_title.is_empty()).then_some(sniff.page_title),
        };
        let sniff_bypass_proxy =
            bypass_proxy || (is_cn_direct_url(&sniff.media_url, &rules) && active_proxy.is_some());

        emit_progress(10.0, "downloading", "已捕获媒体流，正在回交 yt-dlp 下载");
        if let Err(second_err) = run_ytdlp_download(
            &ytdlp,
            ffmpeg.as_deref(),
            plugin_dir.as_deref(),
            deno_path.as_deref(),
            sniff_bypass_proxy,
            &rules,
            &sniff.media_url,
            quality,
            container,
            false,
            effective_cookies_path.as_deref(),
            staging.path(),
            Some(&sniff_opts),
            on_progress,
        ) {
            let _ = cleanup_part_files(staging.path());
            return Err(("YTDLP_ERROR".to_string(), second_err.message));
        }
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
