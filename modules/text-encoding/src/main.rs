mod converter;

use std::path::Path;

use hz_sdk::{emit_error, emit_log, emit_progress, emit_result, load_params};
use serde::Deserialize;

use crate::converter::{convert_file, TargetEncoding};

#[derive(Debug, Deserialize)]
struct TextEncodingParams {
    files: Vec<String>,
    #[serde(default = "default_target")]
    target_encoding: String,
    #[serde(default)]
    write_utf8_bom: bool,
    #[serde(default)]
    output_dir: String,
    #[serde(default = "default_true")]
    create_backup: bool,
}

fn default_target() -> String {
    "utf-8".to_string()
}

fn default_true() -> bool {
    true
}

fn run() -> Result<(), (String, String)> {
    let params: TextEncodingParams =
        load_params().map_err(|e| ("INVALID_PARAMS".to_string(), e))?;

    if params.files.is_empty() {
        return Err(("MISSING_INPUT".to_string(), "请至少选择一个待转换的文本文件".to_string()));
    }

    let target = TargetEncoding::parse(&params.target_encoding)
        .map_err(|e| ("INVALID_ENCODING".to_string(), e))?;

    let output_dir_str = params.output_dir.trim();
    let output_dir = if output_dir_str.is_empty() {
        None
    } else {
        Some(Path::new(output_dir_str))
    };

    let mode_desc = match output_dir {
        Some(d) => format!("输出至目录 {}", d.display()),
        None if params.create_backup => "原地覆盖（自动生成 .bak 备份）".to_string(),
        None => "原地覆盖（不备份）".to_string(),
    };
    emit_log(
        "info",
        &format!(
            "开始批量编码转换：{} 个文件 -> {}（{}）",
            params.files.len(),
            target.label(),
            mode_desc
        ),
    );

    let total = params.files.len();
    let mut outputs = Vec::new();
    let mut skipped = 0usize;

    for (idx, file_str) in params.files.iter().enumerate() {
        let src = Path::new(file_str);
        match convert_file(
            src,
            target,
            params.write_utf8_bom,
            output_dir,
            params.create_backup,
        ) {
            Ok(outcome) => {
                let mut msg = format!(
                    "[{}/{}] {} : {} -> {}",
                    idx + 1,
                    total,
                    src.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| file_str.clone()),
                    outcome.source_encoding,
                    target.label()
                );
                if outcome.had_unmappable {
                    msg.push_str("（警告：部分字符无法映射至目标编码，已替换）");
                }
                if let Some(bak) = &outcome.backup_path {
                    msg.push_str(&format!("，已备份至 {}", bak.display()));
                }
                emit_log(if outcome.had_unmappable { "warn" } else { "info" }, &msg);
                outputs.push(outcome.output_path.to_string_lossy().to_string());
            }
            Err(err) => {
                skipped += 1;
                emit_log("error", &format!("[{}/{}] 跳过 {}: {err}", idx + 1, total, file_str));
            }
        }

        let percent = ((idx + 1) as f64 / total as f64) * 100.0;
        emit_progress(
            percent,
            "converting",
            &format!("已处理 {}/{} 个文件", idx + 1, total),
        );
    }

    if outputs.is_empty() {
        return Err((
            "ALL_FAILED".to_string(),
            format!("未能成功转换任何文件（共跳过 {skipped} 个）"),
        ));
    }

    let summary = if skipped > 0 {
        format!("成功转换 {} 个文件，跳过 {} 个", outputs.len(), skipped)
    } else {
        format!("成功转换 {} 个文件 -> {}", outputs.len(), target.label())
    };
    let primary_out = output_dir
        .map(|d| d.to_string_lossy().to_string())
        .or_else(|| outputs.first().cloned());
    emit_result(&summary, primary_out.as_deref(), &outputs);
    Ok(())
}

fn main() {
    if let Err((code, msg)) = run() {
        emit_error(&code, &msg);
        std::process::exit(1);
    }
}
