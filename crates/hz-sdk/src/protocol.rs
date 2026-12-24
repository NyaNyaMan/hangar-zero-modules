use std::io::{self, Write};

use serde_json::{json, Value};

fn emit_json(value: Value) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{value}");
    let _ = stdout.flush();
}

pub fn format_progress(percent: f64, stage: &str, message: &str) -> Value {
    let clamped = (percent.clamp(0.0, 100.0) * 10.0).round() / 10.0;
    json!({
        "type": "progress",
        "percent": clamped,
        "stage": stage,
        "message": message,
    })
}

pub fn emit_progress(percent: f64, stage: &str, message: &str) {
    emit_json(format_progress(percent, stage, message));
}

pub fn format_log(level: &str, message: &str) -> Value {
    json!({
        "type": "log",
        "level": level,
        "message": message,
    })
}

pub fn emit_log(level: &str, message: &str) {
    emit_json(format_log(level, message));
}

pub fn format_result(summary: &str, output_path: Option<&str>, outputs: &[String]) -> Value {
    json!({
        "type": "result",
        "success": true,
        "summary": summary,
        "output_path": output_path,
        "outputs": outputs,
    })
}

pub fn emit_result(summary: &str, output_path: Option<&str>, outputs: &[String]) {
    emit_json(format_result(summary, output_path, outputs));
}

pub fn emit_done(summary: &str, output_path: Option<&str>, outputs: &[String]) {
    emit_result(summary, output_path, outputs);
}

pub fn format_error(code: &str, message: &str) -> Value {
    json!({
        "type": "error",
        "code": code,
        "message": message,
    })
}

pub fn emit_error(code: &str, message: &str) {
    emit_json(format_error(code, message));
}
