use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;
use std::thread;

use hz_sdk::{format_bytes, new_hidden_command, parse_ffmpeg_progress_us};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    H265,
    Av1,
}

impl VideoCodec {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "h264" | "avc" | "x264" => Ok(Self::H264),
            "h265" | "hevc" | "x265" => Ok(Self::H265),
            "av1" => Ok(Self::Av1),
            other => Err(format!("不支持的视频编码格式: {other}")),
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Av1 => "av1",
        }
    }

    pub fn hw_candidates(self) -> &'static [&'static str] {
        match self {
            Self::H264 => &["h264_nvenc", "h264_qsv", "h264_amf"],
            Self::H265 => &["hevc_nvenc", "hevc_qsv", "hevc_amf"],
            Self::Av1 => &["av1_nvenc", "av1_qsv", "av1_amf"],
        }
    }

    pub fn cpu_candidates(self) -> &'static [&'static str] {
        match self {
            Self::H264 => &["libx264"],
            Self::H265 => &["libx265"],
            Self::Av1 => &["libsvtav1", "libaom-av1"],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityPreset {
    High,
    Balanced,
    Compact,
}

impl QualityPreset {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "high" => Ok(Self::High),
            "balanced" => Ok(Self::Balanced),
            "compact" => Ok(Self::Compact),
            other => Err(format!("不支持的画质档位: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioMode {
    Copy,
    Aac,
}

impl AudioMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "copy" => Ok(Self::Copy),
            "aac" => Ok(Self::Aac),
            other => Err(format!("不支持的音频处理模式: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwAccelMode {
    Auto,
    Cpu,
}

impl HwAccelMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "cpu" => Ok(Self::Cpu),
            other => Err(format!("不支持的硬件加速策略: {other}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderSelection {
    pub chosen: String,
    pub cpu_fallback: String,
    pub is_hardware: bool,
}

pub fn parse_available_encoders(stdout: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with("Encoders:") {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let flags = match parts.next() {
            Some(f) if f.len() == 6 => f,
            _ => continue,
        };
        if !flags.starts_with('V') {
            continue;
        }
        if let Some(name) = parts.next() {
            set.insert(name.to_string());
        }
    }
    set
}

fn probe_encoder_usable(ffmpeg: &Path, encoder: &str) -> bool {
    let mut cmd = new_hidden_command(ffmpeg);
    cmd.args([
        "-hide_banner",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=256x256:d=0.1",
        "-frames:v",
        "1",
        "-c:v",
        encoder,
        "-f",
        "null",
        "-",
    ])
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    cmd.status().map(|s| s.success()).unwrap_or(false)
}

pub fn detect_best_encoder(
    ffmpeg: &Path,
    codec: VideoCodec,
    hw_mode: HwAccelMode,
) -> Result<EncoderSelection, String> {
    let mut cmd = new_hidden_command(ffmpeg);
    cmd.args(["-hide_banner", "-encoders"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let available = cmd
        .output()
        .ok()
        .map(|o| parse_available_encoders(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();

    let cpu_fallback = codec
        .cpu_candidates()
        .iter()
        .find(|enc| available.contains(**enc))
        .copied()
        .unwrap_or(codec.cpu_candidates()[0])
        .to_string();

    if hw_mode == HwAccelMode::Auto {
        for cand in codec.hw_candidates() {
            if available.contains(*cand) && probe_encoder_usable(ffmpeg, cand) {
                return Ok(EncoderSelection {
                    chosen: (*cand).to_string(),
                    cpu_fallback,
                    is_hardware: true,
                });
            }
        }
    }

    if !available.is_empty() && !available.contains(&cpu_fallback) {
        return Err(format!(
            "当前 FFmpeg 未编译 {} 所需编码器（尝试过 {:?}）",
            codec.tag(),
            codec.cpu_candidates()
        ));
    }

    Ok(EncoderSelection {
        chosen: cpu_fallback.clone(),
        cpu_fallback,
        is_hardware: false,
    })
}

pub fn build_encode_args(
    input: &Path,
    output: &Path,
    encoder: &str,
    codec: VideoCodec,
    quality: QualityPreset,
    audio_mode: AudioMode,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    for a in ["-y", "-v", "warning", "-progress", "pipe:1", "-nostats", "-i"] {
        args.push(a.into());
    }
    args.push(input.as_os_str().to_os_string());

    args.push("-c:v".into());
    args.push(encoder.into());

    if encoder.ends_with("_nvenc") {
        let (preset, cq) = match (codec, quality) {
            (VideoCodec::H264, QualityPreset::High) => ("p6", "19"),
            (VideoCodec::H264, QualityPreset::Balanced) => ("p5", "24"),
            (VideoCodec::H264, QualityPreset::Compact) => ("p4", "29"),
            (VideoCodec::H265, QualityPreset::High) => ("p6", "21"),
            (VideoCodec::H265, QualityPreset::Balanced) => ("p5", "26"),
            (VideoCodec::H265, QualityPreset::Compact) => ("p4", "31"),
            (VideoCodec::Av1, QualityPreset::High) => ("p6", "24"),
            (VideoCodec::Av1, QualityPreset::Balanced) => ("p5", "30"),
            (VideoCodec::Av1, QualityPreset::Compact) => ("p4", "36"),
        };
        for a in ["-preset", preset, "-rc", "vbr", "-cq", cq, "-b:v", "0"] {
            args.push(a.into());
        }
    } else if encoder.ends_with("_qsv") {
        let (preset, q) = match (codec, quality) {
            (VideoCodec::H264, QualityPreset::High) => ("slower", "19"),
            (VideoCodec::H264, QualityPreset::Balanced) => ("medium", "24"),
            (VideoCodec::H264, QualityPreset::Compact) => ("faster", "29"),
            (VideoCodec::H265, QualityPreset::High) => ("slower", "21"),
            (VideoCodec::H265, QualityPreset::Balanced) => ("medium", "26"),
            (VideoCodec::H265, QualityPreset::Compact) => ("faster", "31"),
            (VideoCodec::Av1, QualityPreset::High) => ("slow", "24"),
            (VideoCodec::Av1, QualityPreset::Balanced) => ("medium", "30"),
            (VideoCodec::Av1, QualityPreset::Compact) => ("faster", "36"),
        };
        for a in ["-preset", preset, "-global_quality", q] {
            args.push(a.into());
        }
    } else if encoder.ends_with("_amf") {
        let (amf_quality, qp) = match (codec, quality) {
            (VideoCodec::H264, QualityPreset::High) => ("quality", "19"),
            (VideoCodec::H264, QualityPreset::Balanced) => ("balanced", "24"),
            (VideoCodec::H264, QualityPreset::Compact) => ("speed", "29"),
            (VideoCodec::H265, QualityPreset::High) => ("quality", "21"),
            (VideoCodec::H265, QualityPreset::Balanced) => ("balanced", "26"),
            (VideoCodec::H265, QualityPreset::Compact) => ("speed", "31"),
            (VideoCodec::Av1, QualityPreset::High) => ("quality", "24"),
            (VideoCodec::Av1, QualityPreset::Balanced) => ("balanced", "30"),
            (VideoCodec::Av1, QualityPreset::Compact) => ("speed", "36"),
        };
        for a in [
            "-quality",
            amf_quality,
            "-rc",
            "cqp",
            "-qp_i",
            qp,
            "-qp_p",
            qp,
        ] {
            args.push(a.into());
        }
    } else if encoder == "libsvtav1" {
        let (preset, crf) = match quality {
            QualityPreset::High => ("6", "24"),
            QualityPreset::Balanced => ("8", "30"),
            QualityPreset::Compact => ("10", "36"),
        };
        for a in ["-preset", preset, "-crf", crf] {
            args.push(a.into());
        }
    } else if encoder == "libaom-av1" {
        let (cpu_used, crf) = match quality {
            QualityPreset::High => ("4", "24"),
            QualityPreset::Balanced => ("6", "32"),
            QualityPreset::Compact => ("8", "38"),
        };
        for a in ["-cpu-used", cpu_used, "-crf", crf, "-b:v", "0"] {
            args.push(a.into());
        }
    } else if encoder == "libx265" {
        let (preset, crf) = match quality {
            QualityPreset::High => ("slow", "20"),
            QualityPreset::Balanced => ("medium", "25"),
            QualityPreset::Compact => ("fast", "30"),
        };
        for a in ["-preset", preset, "-crf", crf] {
            args.push(a.into());
        }
    } else {
        // libx264 default
        let (preset, crf) = match quality {
            QualityPreset::High => ("slow", "18"),
            QualityPreset::Balanced => ("medium", "23"),
            QualityPreset::Compact => ("fast", "28"),
        };
        for a in ["-preset", preset, "-crf", crf] {
            args.push(a.into());
        }
    }

    for a in ["-pix_fmt", "yuv420p"] {
        args.push(a.into());
    }
    if codec == VideoCodec::H265 {
        for a in ["-tag:v", "hvc1"] {
            args.push(a.into());
        }
    }

    match audio_mode {
        AudioMode::Copy => {
            for a in ["-c:a", "copy"] {
                args.push(a.into());
            }
        }
        AudioMode::Aac => {
            let bitrate = if quality == QualityPreset::High {
                "192k"
            } else {
                "128k"
            };
            for a in ["-c:a", "aac", "-b:a", bitrate] {
                args.push(a.into());
            }
        }
    }

    for a in ["-movflags", "+faststart"] {
        args.push(a.into());
    }
    args.push(output.as_os_str().to_os_string());
    args
}

pub fn format_size_comparison(before: u64, after: u64) -> String {
    if before == 0 {
        return format!("{} -> {}", format_bytes(before), format_bytes(after));
    }
    let delta = after as f64 - before as f64;
    let pct = (delta / before as f64) * 100.0;
    if pct <= 0.0 {
        format!(
            "{} -> {}（缩减 {:.1}%）",
            format_bytes(before),
            format_bytes(after),
            -pct
        )
    } else {
        format!(
            "{} -> {}（增大 {:.1}%）",
            format_bytes(before),
            format_bytes(after),
            pct
        )
    }
}

pub fn run_ffmpeg_encode<F>(
    ffmpeg: &Path,
    input: &Path,
    output: &Path,
    encoder: &str,
    codec: VideoCodec,
    quality: QualityPreset,
    audio_mode: AudioMode,
    duration_secs: Option<f64>,
    on_progress: F,
) -> Result<(), String>
where
    F: Fn(f64),
{
    let args = build_encode_args(input, output, encoder, codec, quality, audio_mode);
    let mut cmd = new_hidden_command(ffmpeg);
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 FFmpeg 失败 ({}): {e}", ffmpeg.display()))?;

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
            format!("FFmpeg 压制失败（exit {code}）")
        } else {
            format!("FFmpeg 压制失败（exit {code}）: {detail}")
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
    fn parses_available_video_encoders_only() {
        let sample = "\
Encoders:
 V..... = Video
 ------
 V....D libx264              libx264 H.264 / AVC
 V....D h264_nvenc           NVIDIA NVENC H.264 encoder
 V....D libsvtav1            SVT-AV1
 A....D aac                  AAC
";
        let set = parse_available_encoders(sample);
        assert!(set.contains("libx264"));
        assert!(set.contains("h264_nvenc"));
        assert!(set.contains("libsvtav1"));
        assert!(!set.contains("aac"));
    }

    #[test]
    fn builds_cpu_and_hw_encode_args() {
        let nvenc = to_strings(build_encode_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            "hevc_nvenc",
            VideoCodec::H265,
            QualityPreset::Balanced,
            AudioMode::Copy,
        ));
        assert!(nvenc.windows(2).any(|w| w == ["-c:v", "hevc_nvenc"]));
        assert!(nvenc.windows(2).any(|w| w == ["-tag:v", "hvc1"]));
        assert!(nvenc.windows(2).any(|w| w == ["-c:a", "copy"]));

        let svt = to_strings(build_encode_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            "libsvtav1",
            VideoCodec::Av1,
            QualityPreset::Compact,
            AudioMode::Aac,
        ));
        assert!(svt.windows(2).any(|w| w == ["-c:v", "libsvtav1"]));
        assert!(svt.windows(2).any(|w| w == ["-crf", "36"]));
        assert!(svt.windows(2).any(|w| w == ["-c:a", "aac"]));
        assert!(svt.windows(2).any(|w| w == ["-b:a", "128k"]));

        let amf = to_strings(build_encode_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            "h264_amf",
            VideoCodec::H264,
            QualityPreset::High,
            AudioMode::Aac,
        ));
        assert!(amf.windows(2).any(|w| w == ["-quality", "quality"]));
        assert!(amf.windows(2).any(|w| w == ["-b:a", "192k"]));
    }

    #[test]
    fn formats_size_comparison_for_shrink_and_grow() {
        let shrink = format_size_comparison(100 * 1024 * 1024, 40 * 1024 * 1024);
        assert!(shrink.contains("缩减 60.0%"), "got: {shrink}");
        let grow = format_size_comparison(10 * 1024 * 1024, 12 * 1024 * 1024);
        assert!(grow.contains("增大 20.0%"), "got: {grow}");
    }
}
