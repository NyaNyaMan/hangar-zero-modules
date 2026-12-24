pub mod params;
pub mod protocol;
pub mod runtime;
pub mod temp;

pub use params::load_params;
pub use protocol::{emit_done, emit_error, emit_log, emit_progress, emit_result};
pub use runtime::{
    default_downloads_dir, extract_url, format_bytes, new_hidden_command, new_ytdlp_command,
    parse_ffmpeg_progress_us, probe_duration_secs, proxy_summary, resolve_deno, resolve_ffmpeg,
    resolve_ffprobe, resolve_ytdlp, unique_output_path,
};
pub use temp::TempDirGuard;

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::fs;

    #[derive(Debug, Deserialize, PartialEq)]
    struct SampleParams {
        name: String,
        count: u32,
    }

    #[test]
    fn params_loader_prioritizes_cli_over_env() {
        let args = vec![
            "--params-json".to_string(),
            r#"{"name":"cli","count":7}"#.to_string(),
        ];
        let parsed: SampleParams = params::load_params_from_args_and_env(&args, |key| {
            if key == "HANGAR_PARAMS_JSON" {
                Some(r#"{"name":"env","count":1}"#.to_string())
            } else {
                None
            }
        })
        .expect("parse cli params");
        assert_eq!(
            parsed,
            SampleParams {
                name: "cli".to_string(),
                count: 7,
            }
        );
    }

    #[test]
    fn params_loader_reads_hangar_params_file() {
        let tmp = TempDirGuard::new("sdk-params").expect("tempdir");
        let file_path = tmp.path().join("params.json");
        fs::write(&file_path, r#"{"name":"file","count":42}"#).expect("write");

        let parsed: SampleParams = params::load_params_from_args_and_env(&[], |key| {
            if key == "HANGAR_PARAMS_FILE" {
                Some(file_path.to_string_lossy().to_string())
            } else {
                None
            }
        })
        .expect("parse file params");
        assert_eq!(
            parsed,
            SampleParams {
                name: "file".to_string(),
                count: 42,
            }
        );
    }

    #[test]
    fn protocol_formats_match_plugin_spec_v1() {
        let p = protocol::format_progress(42.56, "transcoding", "half");
        assert_eq!(p["type"], "progress");
        assert_eq!(p["percent"], 42.6);

        let r = protocol::format_result("done", Some("C:\\out.gif"), &["C:\\out.gif".to_string()]);
        assert_eq!(r["type"], "result");
        assert_eq!(r["success"], true);
        assert_eq!(r["outputs"][0], "C:\\out.gif");

        let e = protocol::format_error("MISSING_INPUT", "missing");
        assert_eq!(e["type"], "error");
        assert_eq!(e["code"], "MISSING_INPUT");
    }

    #[test]
    fn temp_dir_guard_cleans_up_on_drop() {
        let captured = {
            let guard = TempDirGuard::new("sdk-drop").expect("tempdir");
            let p = guard.path().to_path_buf();
            fs::write(p.join("x.txt"), b"hi").expect("write");
            assert!(p.exists());
            p
        };
        assert!(!captured.exists());
    }

    #[test]
    fn ffmpeg_progress_parser_handles_us_ms_and_hms() {
        assert!((parse_ffmpeg_progress_us("out_time_us=12500000").unwrap() - 12.5).abs() < 0.001);
        assert!((parse_ffmpeg_progress_us("out_time_ms=3000000").unwrap() - 3.0).abs() < 0.001);
        assert!((parse_ffmpeg_progress_us("out_time=00:01:30.500000").unwrap() - 90.5).abs() < 0.001);
        assert!(parse_ffmpeg_progress_us("out_time_us=N/A").is_none());
        assert!(parse_ffmpeg_progress_us("fps=29.97").is_none());
    }

    #[test]
    fn format_bytes_scales_units_cleanly() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.00 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[test]
    fn unique_output_path_preserves_utf8_and_deduplicates() {
        let tmp = TempDirGuard::new("sdk-unique").expect("tempdir");
        let p1 = unique_output_path(tmp.path(), "测试:视频*01", "mp4");
        assert_eq!(p1.file_name().unwrap().to_string_lossy(), "测试_视频_01.mp4");
        fs::write(&p1, b"x").expect("write");
        let p2 = unique_output_path(tmp.path(), "测试:视频*01", "mp4");
        assert_eq!(p2.file_name().unwrap().to_string_lossy(), "测试_视频_01_1.mp4");
    }

    #[test]
    fn extract_url_handles_bilibili_share_punctuation_and_pure_links() {
        assert_eq!(
            extract_url("【超实用工具】 https://b23.tv/AbCdEf1"),
            Some("https://b23.tv/AbCdEf1".to_string())
        );
        assert_eq!(
            extract_url("快看https://b23.tv/xyz123。真不错"),
            Some("https://b23.tv/xyz123".to_string())
        );
        assert_eq!(
            extract_url("【https://b23.tv/xyz123】"),
            Some("https://b23.tv/xyz123".to_string())
        );
        assert_eq!(
            extract_url("(https://x.com/user/status/12345)."),
            Some("https://x.com/user/status/12345".to_string())
        );
        assert_eq!(
            extract_url("https://www.bilibili.com/video/BV1xx411c7mD?p=1"),
            Some("https://www.bilibili.com/video/BV1xx411c7mD?p=1".to_string())
        );
        assert_eq!(extract_url("这里没有链接"), None);
        assert_eq!(extract_url("https://"), None);
        assert_eq!(
            extract_url("6.41 复制打开抖音，看看【某某作品】 https://v.douyin.com/iRNBhojb/ 复制此链接"),
            Some("https://v.douyin.com/iRNBhojb/".to_string())
        );
        assert_eq!(
            extract_url("74 笔记标题好物分享 http://xhslink.com/a/AbCdEf，复制本条信息打开小红书"),
            Some("http://xhslink.com/a/AbCdEf".to_string())
        );
        assert_eq!(
            extract_url("快手好视频https://v.kuaishou.com/xyz123！快来围观"),
            Some("https://v.kuaishou.com/xyz123".to_string())
        );
        assert_eq!(
            extract_url("微博分享【热搜】https://weibo.com/1234567/AbCdEfG）"),
            Some("https://weibo.com/1234567/AbCdEfG".to_string())
        );
    }

    #[test]
    fn new_ytdlp_command_sets_utf8_env_and_encoding_flag() {
        use std::ffi::OsStr;
        let cmd = new_ytdlp_command("yt-dlp.exe");
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, vec!["--encoding", "utf-8"]);

        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("PYTHONUTF8"), Some(OsStr::new("1")))));
        assert!(envs.contains(&(OsStr::new("PYTHONIOENCODING"), Some(OsStr::new("utf-8")))));
    }
}
