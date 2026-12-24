mod converter;

use std::fs;
use std::path::{Path, PathBuf};

use hz_sdk::{
    default_downloads_dir, emit_done, emit_error, emit_log, emit_progress, format_bytes,
    load_params, probe_duration_secs, resolve_ffmpeg, unique_output_path,
};
use serde::Deserialize;

use crate::converter::{run_ffmpeg_convert, ConvertMode, MediaCategory, TargetFormat};

#[derive(Debug, Deserialize)]
struct FormatConvertParams {
    #[serde(default)]
    files: Vec<String>,
    #[serde(default = "default_target_format")]
    target_format: String,
    #[serde(default = "default_convert_mode")]
    convert_mode: String,
    #[serde(default)]
    output_dir: String,
}

fn default_target_format() -> String {
    "mp4".to_string()
}

fn default_convert_mode() -> String {
    "copy".to_string()
}

fn run() -> Result<(), (String, String)> {
    let params: FormatConvertParams =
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
            "请至少选择一个待转换的媒体文件".to_string(),
        ));
    }

    let target_format = TargetFormat::parse(&params.target_format)
        .map_err(|e| ("INVALID_PARAMS".to_string(), e))?;
    let requested_mode = ConvertMode::parse(&params.convert_mode)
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

    let total = valid_files.len();
    emit_log(
        "info",
        &format!(
            "开始批量格式转换：共 {total} 个文件 -> .{}（模式: {}）",
            target_format.ext(),
            if target_format.category() == MediaCategory::Image {
                "image-encode"
            } else if requested_mode == ConvertMode::Copy {
                "copy (失败自动回退 reencode)"
            } else {
                "reencode"
            }
        ),
    );

    let mut outputs: Vec<String> = Vec::new();
    let mut converted = 0usize;

    for (idx, src) in valid_files.iter().enumerate() {
        let file_label = src
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| src.display().to_string());

        if !src.is_file() {
            return Err((
                "MISSING_INPUT".to_string(),
                format!("输入文件不存在: {}", src.display()),
            ));
        }

        let out_dir = custom_out_dir
            .clone()
            .or_else(|| src.parent().map(Path::to_path_buf))
            .unwrap_or_else(default_downloads_dir);
        fs::create_dir_all(&out_dir)
            .map_err(|e| ("IO_ERROR".to_string(), format!("创建输出目录失败: {e}")))?;

        let stem = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("converted");
        let dst = unique_output_path(&out_dir, stem, target_format.ext());

        let slot_start = (idx as f64 / total as f64) * 100.0;
        let slot_span = 100.0 / total as f64;
        let duration = if target_format.category() == MediaCategory::Image {
            None
        } else {
            probe_duration_secs(&ffmpeg, src)
        };

        emit_progress(
            slot_start,
            "converting",
            &format!("[{}/{total}] 正在转换 {file_label}", idx + 1),
        );

        let initial_mode = if target_format.category() == MediaCategory::Image {
            ConvertMode::Reencode
        } else {
            requested_mode
        };

        let mut used_mode = initial_mode;
        let res = run_ffmpeg_convert(
            &ffmpeg,
            src,
            &dst,
            target_format,
            initial_mode,
            duration,
            |pct| {
                emit_progress(
                    slot_start + (pct / 100.0) * slot_span,
                    "converting",
                    &format!("[{}/{total}] {file_label} ({pct:.1}%)", idx + 1),
                );
            },
        );

        if let Err(copy_err) = res {
            if initial_mode == ConvertMode::Copy && target_format.category() != MediaCategory::Image
            {
                let _ = fs::remove_file(&dst);
                emit_log(
                    "warn",
                    &format!(
                        "[{}/{total}] 无损转封装失败（{file_label}），自动回退兼容重编码: {copy_err}",
                        idx + 1
                    ),
                );
                used_mode = ConvertMode::Reencode;
                run_ffmpeg_convert(
                    &ffmpeg,
                    src,
                    &dst,
                    target_format,
                    ConvertMode::Reencode,
                    duration,
                    |pct| {
                        emit_progress(
                            slot_start + (pct / 100.0) * slot_span,
                            "reencoding",
                            &format!("[{}/{total}] 兼容重编码 {file_label} ({pct:.1}%)", idx + 1),
                        );
                    },
                )
                .map_err(|e| ("FFMPEG_ERROR".to_string(), format!("{file_label}: {e}")))?;
            } else {
                let _ = fs::remove_file(&dst);
                return Err(("FFMPEG_ERROR".to_string(), format!("{file_label}: {copy_err}")));
            }
        }

        let in_bytes = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
        let out_bytes = fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
        let out_str = dst.to_string_lossy().to_string();
        let mode_label = if target_format.category() == MediaCategory::Image {
            "图片编码"
        } else if used_mode == ConvertMode::Copy {
            "无损转封装"
        } else {
            "兼容重编码"
        };
        emit_log(
            "info",
            &format!(
                "[{}/{total}] 完成 [{mode_label}]: {file_label} ({}) -> {} ({})",
                idx + 1,
                format_bytes(in_bytes),
                dst.display(),
                format_bytes(out_bytes)
            ),
        );
        outputs.push(out_str);
        converted += 1;
    }

    emit_progress(100.0, "completed", "全部文件格式转换完成");
    emit_done(
        &format!("已转换 {converted} 个文件为 .{}", target_format.ext()),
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
