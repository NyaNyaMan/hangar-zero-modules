use std::fs;

use serde::de::DeserializeOwned;

pub fn load_params<T: DeserializeOwned>() -> Result<T, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get_env = |key: &str| std::env::var(key).ok();
    load_params_from_args_and_env(&args, get_env)
}

pub fn load_params_from_args_and_env<T, F>(args: &[String], get_env: F) -> Result<T, String>
where
    T: DeserializeOwned,
    F: Fn(&str) -> Option<String>,
{
    let mut i = 0;
    let mut cli_file: Option<String> = None;
    let mut cli_json: Option<String> = None;

    while i < args.len() {
        match args[i].as_str() {
            "--params-file" => {
                if let Some(val) = args.get(i + 1) {
                    cli_file = Some(val.clone());
                }
                i += 2;
            }
            "--params-json" => {
                if let Some(val) = args.get(i + 1) {
                    cli_json = Some(val.clone());
                }
                i += 2;
            }
            _ => i += 1,
        }
    }

    if let Some(path) = cli_file.filter(|s| !s.trim().is_empty()) {
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("无法读取参数文件 {path}: {e}"))?;
        return serde_json::from_str::<T>(&raw)
            .map_err(|e| format!("解析参数文件 JSON 失败: {e}"));
    }

    if let Some(json_str) = cli_json.filter(|s| !s.trim().is_empty()) {
        return serde_json::from_str::<T>(&json_str)
            .map_err(|e| format!("解析 --params-json 失败: {e}"));
    }

    if let Some(path) = get_env("HANGAR_PARAMS_FILE").filter(|s| !s.trim().is_empty()) {
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("无法读取 HANGAR_PARAMS_FILE ({path}): {e}"))?;
        return serde_json::from_str::<T>(&raw)
            .map_err(|e| format!("解析 HANGAR_PARAMS_FILE JSON 失败: {e}"));
    }

    if let Some(json_str) = get_env("HANGAR_PARAMS_JSON").filter(|s| !s.trim().is_empty()) {
        return serde_json::from_str::<T>(&json_str)
            .map_err(|e| format!("解析 HANGAR_PARAMS_JSON 失败: {e}"));
    }

    Err("未找到模块参数（需提供 --params-file、--params-json 或 HANGAR_PARAMS_* 环境变量）".to_string())
}
