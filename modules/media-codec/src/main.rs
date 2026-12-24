mod encoder;

use std::fs;
use std::path::{Path, PathBuf};

use hz_sdk::{
    default_downloads_dir, emit_done, emit_error, emit_log, emit_progress, load_params,
    probe_duration_secs, resolve_ffmpeg, unique_output_path,
};
use serde::Deserialize;

use crate::encoder::{
    detect_best_encoder, format_size_comparison, run_ffmpeg_encode, AudioMode, HwAccelMode,
    QualityPreset, VideoCodec,
};

#[derive(Debug, Deserialize)]
struct MediaCodecParams {
    #[serde(default)]
    files: Vec<String>,
    #[serde(default = "default_video_codec")]
    video_codec: String,
    #[serde(default = "default_quality_preset")]
    quality_preset: String,
    #[serde(default = "default_audio_mode")]
    audio_mode: String,
    #[serde(default = "default_hw_accel")]
    hw_accel: String,
    #[serde(default)]
    output_dir: String,
}

fn default_video_codec() -> String {
    "h264".to_string()
}

fn default_quality_preset() -> String {
    "balanced".to_string()
}

fn default_audio_mode() -> String {
    "copy".to_string()
}

fn default_hw_accel() -> String {
    "auto".to_string()
}

fn run() -> Result<(), (String, String)> {
    let params: MediaCodecParams =
        load_params().map_err(|e| ("INVALID_PARAMS".to_string(), e))?;

    let valid_files: Vec<PathBuf> = params
        .files
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();

    if valid_files.is_empty() {
        return Err((
            "MISSING_INPUT".to_string(),
            "请至少选择一个待压制的视频文件".to_string(),
        ));
    }

    let codec = VideoCodec::parse(&params.video_codec)
        .map_err(|e| ("INVALID_PARAMS".to_string(), e))?;
    let quality = QualityPreset::parse(&params.quality_preset)
        .map_err(|e| ("INVALID_PARAMS".to_string(), e))?;
    let audio_mode = AudioMode::parse(&params.audio_mode)
        .map_err(|e| ("INVALID_PARAMS".to_string(), e))?;
    let hw_mode = HwAccelMode::parse(&params.hw_accel)
        .map_err(|e| ("INVALID_PARAMS".to_string(), e))?;

    let ffmpeg = resolve_ffmpeg().ok_or_else(|| {
        (
            "MISSING_RUNTIME".to_string(),
            "未找到 ffmpeg.exe，请在「设置 → 运行环境管理」中安装或手动绑定".to_string(),
        )
    })?;

    let custom_out_dir = {
        let trimmed = params.output_dir.trim();
        if trimmed.is_empty() {
            None
        } else {
            let p = PathBuf::from(trimmed);
            fs::create_dir_all(&p)
                .map_err(|e| ("IO_ERROR".to_string(), format!("创建输出目录失败: {e}")))?;
            Some(p)
        }
    };

    let selection = detect_best_encoder(&ffmpeg, codec, hw_mode)
        .map_err(|e| ("ENCODER_ERROR".to_string(), e))?;
    emit_log(
        "info",
        &format!(
            "编码器探测结果：选用 {}（{}），CPU 回退：{}",
            selection.chosen,
            if selection.is_hardware {
                "硬件加速"
            } else {
                "CPU 软编"
            },
            selection.cpu_fallback
        ),
    );

    let total = valid_files.len();
    let mut outputs: Vec<String> = Vec::new();
    let mut total_before: u64 = 0;
    let mut total_after: u64 = 0;

    for (idx, src) in valid_files.iter().enumerate() {
        let file_label = src
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| src.display().to_string());

        if !src.is_file() {
            return Err((
                "MISSING_INPUT".to_string(),
                format!("输入视频文件不存在: {}", src.display()),
            ));
        }

        let out_dir = custom_out_dir
            .clone()
            .or_else(|| src.parent().map(Path::to_path_buf))
            .unwrap_or_else(default_downloads_dir);
        fs::create_dir_all(&out_dir)
            .map_err(|e| ("IO_ERROR".to_string(), format!("创建输出目录失败: {e}")))?;

        let stem = format!(
            "{}_{}",
            src.file_stem().and_then(|s| s.to_str()).unwrap_or("video"),
            codec.tag()
        );
        let dst = unique_output_path(&out_dir, &stem, "mp4");

        let slot_start = (idx as f64 / total as f64) * 100.0;
        let slot_span = 100.0 / total as f64;
        let duration = probe_duration_secs(&ffmpeg, src);
        let before_bytes = fs::metadata(src).map(|m| m.len()).unwrap_or(0);

        emit_progress(
            slot_start,
            "encoding",
            &format!("[{}/{total}] 正在压制 {file_label} ({})", idx + 1, selection.chosen),
        );

        let mut active_encoder = selection.chosen.clone();
        let res = run_ffmpeg_encode(
            &ffmpeg,
            src,
            &dst,
            &active_encoder,
            codec,
            quality,
            audio_mode,
            duration,
            |pct| {
                emit_progress(
                    slot_start + (pct / 100.0) * slot_span,
                    "encoding",
                    &format!(
                        "[{}/{total}] {file_label} · {active_encoder} ({pct:.1}%)",
                        idx + 1
                    ),
                );
            },
        );

        if let Err(hw_err) = res {
            if selection.is_hardware && active_encoder != selection.cpu_fallback {
                let _ = fs::remove_file(&dst);
                emit_log(
                    "warn",
                    &format!(
                        "[{}/{total}] 硬件编码器 {} 失败，平滑回退 CPU 软编 {}: {hw_err}",
                        idx + 1,
                        selection.chosen,
                        selection.cpu_fallback
                    ),
                );
                active_encoder = selection.cpu_fallback.clone();
                run_ffmpeg_encode(
                    &ffmpeg,
                    src,
                    &dst,
                    &active_encoder,
                    codec,
                    quality,
                    audio_mode,
                    duration,
                    |pct| {
                        emit_progress(
                            slot_start + (pct / 100.0) * slot_span,
                            "encoding",
                            &format!(
                                "[{}/{total}] {file_label} · CPU 回退 {active_encoder} ({pct:.1}%)",
                                idx + 1
                            ),
                        );
                    },
                )
                .map_err(|e| ("FFMPEG_ERROR".to_string(), format!("{file_label}: {e}")))?;
            } else {
                let _ = fs::remove_file(&dst);
                return Err(("FFMPEG_ERROR".to_string(), format!("{file_label}: {hw_err}")));
            }
        }

        let after_bytes = fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
        total_before = total_before.saturating_add(before_bytes);
        total_after = total_after.saturating_add(after_bytes);

        emit_log(
            "info",
            &format!(
                "[{}/{total}] 完成 [{active_encoder}]: {file_label} | {} -> {}",
                idx + 1,
                format_size_comparison(before_bytes, after_bytes),
                dst.display()
            ),
        );
        outputs.push(dst.to_string_lossy().to_string());
    }

    let summary = format!(
        "已压制 {} 个视频 | 总体积 {}",
        outputs.len(),
        format_size_comparison(total_before, total_after)
    );
    emit_progress(100.0, "completed", "全部视频压制完成");
    emit_done(&summary, outputs.first().map(String::as_str), &outputs);
    Ok(())
}

fn main() {
    if let Err((code, msg)) = run() {
        emit_error(&code, &msg);
        std::process::exit(1);
    }
}
