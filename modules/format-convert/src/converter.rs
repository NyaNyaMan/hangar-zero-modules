use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;
use std::thread;

use hz_sdk::{new_hidden_command, parse_ffmpeg_progress_us};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCategory {
    Video,
    Audio,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetFormat {
    Mp4,
    Mkv,
    Webm,
    Mov,
    Mp3,
    Flac,
    Wav,
    M4a,
    Png,
    Jpg,
    Webp,
}

impl TargetFormat {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().trim_start_matches('.') {
            "mp4" => Ok(Self::Mp4),
            "mkv" => Ok(Self::Mkv),
            "webm" => Ok(Self::Webm),
            "mov" => Ok(Self::Mov),
            "mp3" => Ok(Self::Mp3),
            "flac" => Ok(Self::Flac),
            "wav" => Ok(Self::Wav),
            "m4a" => Ok(Self::M4a),
            "png" => Ok(Self::Png),
            "jpg" | "jpeg" => Ok(Self::Jpg),
            "webp" => Ok(Self::Webp),
            other => Err(format!("不支持的目标格式: {other}")),
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
            Self::Mov => "mov",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::M4a => "m4a",
            Self::Png => "png",
            Self::Jpg => "jpg",
            Self::Webp => "webp",
        }
    }

    pub fn category(self) -> MediaCategory {
        match self {
            Self::Mp4 | Self::Mkv | Self::Webm | Self::Mov => MediaCategory::Video,
            Self::Mp3 | Self::Flac | Self::Wav | Self::M4a => MediaCategory::Audio,
            Self::Png | Self::Jpg | Self::Webp => MediaCategory::Image,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertMode {
    Copy,
    Reencode,
}

impl ConvertMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "copy" => Ok(Self::Copy),
            "reencode" => Ok(Self::Reencode),
            other => Err(format!("不支持的转换模式: {other}")),
        }
    }
}

pub fn build_ffmpeg_args(
    input: &Path,
    output: &Path,
    format: TargetFormat,
    mode: ConvertMode,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    for a in ["-y", "-v", "warning", "-progress", "pipe:1", "-nostats", "-i"] {
        args.push(a.into());
    }
    args.push(input.as_os_str().to_os_string());

    match format.category() {
        MediaCategory::Image => {
            args.push("-frames:v".into());
            args.push("1".into());
            match format {
                TargetFormat::Jpg => {
                    args.push("-q:v".into());
                    args.push("2".into());
                }
                TargetFormat::Webp => {
                    args.push("-quality".into());
                    args.push("90".into());
                }
                TargetFormat::Png => {}
                _ => {}
            }
        }
        MediaCategory::Audio => {
            args.push("-vn".into());
            match mode {
                ConvertMode::Copy => {
                    args.push("-c:a".into());
                    args.push("copy".into());
                }
                ConvertMode::Reencode => match format {
                    TargetFormat::Mp3 => {
                        for a in ["-c:a", "libmp3lame", "-q:a", "2"] {
                            args.push(a.into());
                        }
                    }
                    TargetFormat::Flac => {
                        for a in ["-c:a", "flac"] {
                            args.push(a.into());
                        }
                    }
                    TargetFormat::Wav => {
                        for a in ["-c:a", "pcm_s16le"] {
                            args.push(a.into());
                        }
                    }
                    TargetFormat::M4a => {
                        for a in ["-c:a", "aac", "-b:a", "192k"] {
                            args.push(a.into());
                        }
                    }
                    _ => {}
                },
            }
        }
        MediaCategory::Video => match mode {
            ConvertMode::Copy => {
                for a in ["-c", "copy"] {
                    args.push(a.into());
                }
                if matches!(format, TargetFormat::Mp4 | TargetFormat::Mov) {
                    for a in ["-movflags", "+faststart"] {
                        args.push(a.into());
                    }
                }
            }
            ConvertMode::Reencode => match format {
                TargetFormat::Webm => {
                    for a in [
                        "-c:v",
                        "libvpx-vp9",
                        "-crf",
                        "32",
                        "-b:v",
                        "0",
                        "-c:a",
                        "libopus",
                        "-b:a",
                        "128k",
                    ] {
                        args.push(a.into());
                    }
                }
                TargetFormat::Mp4 | TargetFormat::Mov | TargetFormat::Mkv => {
                    for a in [
                        "-c:v",
                        "libx264",
                        "-preset",
                        "medium",
                        "-crf",
                        "21",
                        "-pix_fmt",
                        "yuv420p",
                        "-c:a",
                        "aac",
                        "-b:a",
                        "192k",
                    ] {
                        args.push(a.into());
                    }
                    if matches!(format, TargetFormat::Mp4 | TargetFormat::Mov) {
                        for a in ["-movflags", "+faststart"] {
                            args.push(a.into());
                        }
                    }
                }
                _ => {}
            },
        },
    }

    args.push(output.as_os_str().to_os_string());
    args
}

pub fn run_ffmpeg_convert<F>(
    ffmpeg: &Path,
    input: &Path,
    output: &Path,
    format: TargetFormat,
    mode: ConvertMode,
    duration_secs: Option<f64>,
    on_progress: F,
) -> Result<(), String>
where
    F: Fn(f64),
{
    let args = build_ffmpeg_args(input, output, format, mode);
    let mut cmd = new_hidden_command(ffmpeg);
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 FFmpeg 失败 ({}): {e}", ffmpeg.display()))?;

    // Drain stderr concurrently to prevent OS pipe buffer deadlocks.
    let stderr_handle = child.stderr.take().map(|stderr| {
        thread::spawn(move || {
            let mut collected = String::new();
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    collected.push_str(&line);
                    collected.push('\n');
                }
            }
            collected
        })
    });

    if let Some(stdout) = child.stdout.take() {
        let mut last_pct = -1.0f64;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(sec) = parse_ffmpeg_progress_us(&line) {
                if let Some(total) = duration_secs.filter(|d| *d > 0.05) {
                    let pct = ((sec / total) * 100.0).clamp(0.0, 99.9);
                    if pct - last_pct >= 0.5 {
                        last_pct = pct;
                        on_progress(pct);
                    }
                }
            } else if line.trim() == "progress=end" {
                on_progress(100.0);
            }
        }
    }

    let status = child
        .wait()
        .map_err(|e| format!("等待 FFmpeg 进程失败: {e}"))?;
    let stderr_text = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if !status.success() {
        let code = status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let detail = stderr_text.trim();
        return Err(if detail.is_empty() {
            format!("FFmpeg 异常退出（exit {code}）")
        } else {
            format!("FFmpeg 异常退出（exit {code}）: {detail}")
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn parses_supported_formats_and_categories() {
        assert_eq!(TargetFormat::parse(".MP4").unwrap(), TargetFormat::Mp4);
        assert_eq!(TargetFormat::parse("jpeg").unwrap(), TargetFormat::Jpg);
        assert_eq!(TargetFormat::Mp4.category(), MediaCategory::Video);
        assert_eq!(TargetFormat::Flac.category(), MediaCategory::Audio);
        assert_eq!(TargetFormat::Webp.category(), MediaCategory::Image);
        assert!(TargetFormat::parse("avi_unknown").is_err());
    }

    #[test]
    fn builds_video_copy_and_reencode_args() {
        let copy_args = to_strings(build_ffmpeg_args(
            Path::new("in.mkv"),
            Path::new("out.mp4"),
            TargetFormat::Mp4,
            ConvertMode::Copy,
        ));
        assert!(copy_args.windows(2).any(|w| w == ["-c", "copy"]));
        assert!(copy_args.windows(2).any(|w| w == ["-movflags", "+faststart"]));

        let webm_args = to_strings(build_ffmpeg_args(
            Path::new("in.mp4"),
            Path::new("out.webm"),
            TargetFormat::Webm,
            ConvertMode::Reencode,
        ));
        assert!(webm_args.windows(2).any(|w| w == ["-c:v", "libvpx-vp9"]));
        assert!(webm_args.windows(2).any(|w| w == ["-c:a", "libopus"]));

        let h264_args = to_strings(build_ffmpeg_args(
            Path::new("in.mov"),
            Path::new("out.mp4"),
            TargetFormat::Mp4,
            ConvertMode::Reencode,
        ));
        assert!(h264_args.windows(2).any(|w| w == ["-c:v", "libx264"]));
        assert!(h264_args.windows(2).any(|w| w == ["-c:a", "aac"]));
    }

    #[test]
    fn builds_audio_and_image_args() {
        let mp3_args = to_strings(build_ffmpeg_args(
            Path::new("in.mp4"),
            Path::new("out.mp3"),
            TargetFormat::Mp3,
            ConvertMode::Reencode,
        ));
        assert!(mp3_args.iter().any(|a| a == "-vn"));
        assert!(mp3_args.windows(2).any(|w| w == ["-c:a", "libmp3lame"]));

        let jpg_args = to_strings(build_ffmpeg_args(
            Path::new("in.png"),
            Path::new("out.jpg"),
            TargetFormat::Jpg,
            ConvertMode::Copy,
        ));
        assert!(jpg_args.windows(2).any(|w| w == ["-frames:v", "1"]));
        assert!(jpg_args.windows(2).any(|w| w == ["-q:v", "2"]));

        let webp_args = to_strings(build_ffmpeg_args(
            Path::new("in.png"),
            Path::new("out.webp"),
            TargetFormat::Webp,
            ConvertMode::Copy,
        ));
        assert!(webp_args.windows(2).any(|w| w == ["-quality", "90"]));
    }
}
