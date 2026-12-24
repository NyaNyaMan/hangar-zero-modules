use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    Auto,
    ForceGif,
    ForceMp4,
}

impl OutputMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "force_gif" => Ok(Self::ForceGif),
            "force_mp4" => Ok(Self::ForceMp4),
            other => Err(format!("不支持的 output_mode: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    TwitterGif,
    NormalVideo,
}

impl MediaKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::TwitterGif => "Twitter GIF",
            Self::NormalVideo => "普通视频",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetAction {
    ConvertToGif,
    SaveMp4,
}

impl TargetAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::ConvertToGif => "转换为高质量 GIF",
            Self::SaveMp4 => "直接保存原画质 MP4",
        }
    }
}

#[derive(Debug, Clone)]
pub struct MediaItemMeta {
    pub index: usize,
    pub id: String,
    pub kind: MediaKind,
    pub reason: String,
    pub duration_secs: Option<f64>,
}

pub fn decide_action(kind: MediaKind, mode: OutputMode) -> TargetAction {
    match mode {
        OutputMode::ForceGif => TargetAction::ConvertToGif,
        OutputMode::ForceMp4 => TargetAction::SaveMp4,
        OutputMode::Auto => match kind {
            MediaKind::TwitterGif => TargetAction::ConvertToGif,
            MediaKind::NormalVideo => TargetAction::SaveMp4,
        },
    }
}

fn collect_entry_urls(entry: &Value) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(u) = entry.get("url").and_then(|v| v.as_str()) {
        urls.push(u.to_string());
    }
    if let Some(formats) = entry.get("formats").and_then(|v| v.as_array()) {
        for fmt in formats {
            if let Some(u) = fmt.get("url").and_then(|v| v.as_str()) {
                urls.push(u.to_string());
            }
        }
    }
    urls
}

fn has_no_audio_fallback(entry: &Value) -> bool {
    if let Some(formats) = entry.get("formats").and_then(|v| v.as_array()) {
        if !formats.is_empty() {
            let any_audio = formats.iter().any(|fmt| {
                fmt.get("acodec")
                    .and_then(|v| v.as_str())
                    .is_some_and(|c| !c.trim().is_empty() && !c.eq_ignore_ascii_case("none"))
            });
            return !any_audio;
        }
    }

    entry
        .get("acodec")
        .and_then(|v| v.as_str())
        .is_some_and(|c| c.eq_ignore_ascii_case("none"))
}

pub fn classify_ytdlp_entry(entry: &Value) -> (MediaKind, String) {
    let urls = collect_entry_urls(entry);

    if urls.iter().any(|u| u.contains("/tweet_video/")) {
        return (
            MediaKind::TwitterGif,
            "媒体 URL 包含 /tweet_video/".to_string(),
        );
    }

    if urls
        .iter()
        .any(|u| u.contains("/ext_tw_video/") || u.contains("/amplify_video/"))
    {
        return (
            MediaKind::NormalVideo,
            "媒体 URL 包含 /ext_tw_video/ 或 /amplify_video/".to_string(),
        );
    }

    if has_no_audio_fallback(entry) {
        (
            MediaKind::TwitterGif,
            "未命中特征路径，且 acodec == none（无音频轨）兜底判定".to_string(),
        )
    } else {
        (
            MediaKind::NormalVideo,
            "未命中特征路径，默认按普通视频处理".to_string(),
        )
    }
}

pub fn parse_ytdlp_metadata(root: &Value) -> Vec<MediaItemMeta> {
    let entries: Vec<&Value> = match root.get("entries").and_then(|v| v.as_array()) {
        Some(arr) if !arr.is_empty() => arr.iter().collect(),
        _ => vec![root],
    };

    entries
        .into_iter()
        .enumerate()
        .map(|(i, entry)| {
            let (kind, reason) = classify_ytdlp_entry(entry);
            let id = entry
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("media")
                .to_string();
            let duration_secs = entry.get("duration").and_then(|v| v.as_f64());

            MediaItemMeta {
                index: i + 1,
                id,
                kind,
                reason,
                duration_secs,
            }
        })
        .collect()
}

pub fn parse_ffmpeg_probe(stderr: &str) -> (Option<f64>, bool) {
    let mut duration_secs = None;
    let mut has_audio = false;

    for line in stderr.lines() {
        let trimmed = line.trim();
        if duration_secs.is_none() {
            if let Some(pos) = trimmed.find("Duration:") {
                let after = trimmed[pos + 9..].trim();
                let time_part = after.split(',').next().unwrap_or("").trim();
                duration_secs = parse_hms_duration(time_part);
            }
        }
        if trimmed.contains("Stream #") && trimmed.contains("Audio:") {
            has_audio = true;
        }
    }

    (duration_secs, has_audio)
}

fn parse_hms_duration(s: &str) -> Option<f64> {
    let mut parts = s.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + sec)
}

pub fn parse_ytdlp_progress_percent(line: &str) -> Option<f64> {
    if !line.contains("[download]") {
        return None;
    }
    let pct_pos = line.find('%')?;
    let before = line[..pct_pos].trim_end();
    let num_str = before.split_whitespace().last()?;
    num_str.parse::<f64>().ok().map(|v| v.clamp(0.0, 100.0))
}

pub fn parse_ffmpeg_out_time_us(line: &str) -> Option<f64> {
    let trimmed = line.trim();
    let val = trimmed.strip_prefix("out_time_us=")?;
    let us: f64 = val.trim().parse().ok()?;
    if us < 0.0 {
        None
    } else {
        Some(us / 1_000_000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_tweet_video_as_gif() {
        let entry = json!({
            "id": "123",
            "formats": [
                { "url": "https://video.twimg.com/tweet_video/AbCdEf.mp4", "acodec": "none" }
            ]
        });
        let (kind, reason) = classify_ytdlp_entry(&entry);
        assert_eq!(kind, MediaKind::TwitterGif);
        assert!(reason.contains("/tweet_video/"));
    }

    #[test]
    fn classifies_ext_and_amplify_video_as_normal_video() {
        let ext_entry = json!({
            "id": "1",
            "url": "https://video.twimg.com/ext_tw_video/111/pu/vid/1280x720/a.mp4"
        });
        assert_eq!(classify_ytdlp_entry(&ext_entry).0, MediaKind::NormalVideo);

        let amp_entry = json!({
            "id": "2",
            "formats": [
                { "url": "https://video.twimg.com/amplify_video/222/vid/720x1280/b.mp4", "acodec": "mp4a.40.2" }
            ]
        });
        assert_eq!(classify_ytdlp_entry(&amp_entry).0, MediaKind::NormalVideo);
    }

    #[test]
    fn falls_back_to_acodec_none_when_url_has_no_marker() {
        let no_audio = json!({
            "id": "3",
            "formats": [
                { "url": "https://cdn.example.com/clip.mp4", "acodec": "none" }
            ]
        });
        assert_eq!(classify_ytdlp_entry(&no_audio).0, MediaKind::TwitterGif);

        let with_audio = json!({
            "id": "4",
            "formats": [
                { "url": "https://cdn.example.com/clip.mp4", "acodec": "aac" }
            ]
        });
        assert_eq!(classify_ytdlp_entry(&with_audio).0, MediaKind::NormalVideo);
    }

    #[test]
    fn parses_mixed_multi_entry_playlist_metadata() {
        let meta = json!({
            "entries": [
                {
                    "id": "g1",
                    "title": "gif item",
                    "duration": 3.2,
                    "formats": [{ "url": "https://video.twimg.com/tweet_video/x.mp4", "acodec": "none" }]
                },
                {
                    "id": "v1",
                    "title": "video item",
                    "duration": 12.5,
                    "formats": [{ "url": "https://video.twimg.com/ext_tw_video/y.mp4", "acodec": "mp4a.40.2" }]
                }
            ]
        });
        let items = parse_ytdlp_metadata(&meta);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].index, 1);
        assert_eq!(items[0].kind, MediaKind::TwitterGif);
        assert_eq!(items[1].index, 2);
        assert_eq!(items[1].kind, MediaKind::NormalVideo);
    }

    #[test]
    fn output_mode_matrix_matches_spec() {
        assert_eq!(decide_action(MediaKind::TwitterGif, OutputMode::Auto), TargetAction::ConvertToGif);
        assert_eq!(decide_action(MediaKind::NormalVideo, OutputMode::Auto), TargetAction::SaveMp4);
        assert_eq!(decide_action(MediaKind::NormalVideo, OutputMode::ForceGif), TargetAction::ConvertToGif);
        assert_eq!(decide_action(MediaKind::TwitterGif, OutputMode::ForceMp4), TargetAction::SaveMp4);
    }

    #[test]
    fn parses_ffmpeg_probe_and_progress_helpers() {
        let stderr = "  Duration: 00:01:05.50, start: 0.000000, bitrate: 1200 kb/s\n  Stream #0:0: Video: h264\n  Stream #0:1: Audio: aac\n";
        let (dur, has_audio) = parse_ffmpeg_probe(stderr);
        assert!((dur.expect("dur") - 65.5).abs() < 0.01);
        assert!(has_audio);

        assert_eq!(parse_ytdlp_progress_percent("[download]  42.3% of 1.25MiB at 2.1MiB/s"), Some(42.3));
        assert_eq!(parse_ffmpeg_out_time_us("out_time_us=2500000"), Some(2.5));
    }
}
