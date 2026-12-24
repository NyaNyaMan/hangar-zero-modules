use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chardetng::EncodingDetector;
use encoding_rs::{BIG5, GB18030, SHIFT_JIS, UTF_16BE, UTF_16LE};

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16LE_BOM: &[u8] = &[0xFF, 0xFE];
const UTF16BE_BOM: &[u8] = &[0xFE, 0xFF];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetEncoding {
    Utf8,
    Gb18030,
    ShiftJis,
    Big5,
    Utf16Le,
    Utf16Be,
}

impl TargetEncoding {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "utf-8" | "utf8" => Ok(Self::Utf8),
            "gb18030" | "gbk" | "gb2312" => Ok(Self::Gb18030),
            "shift_jis" | "shift-jis" | "sjis" => Ok(Self::ShiftJis),
            "big5" => Ok(Self::Big5),
            "utf-16le" | "utf16le" => Ok(Self::Utf16Le),
            "utf-16be" | "utf16be" => Ok(Self::Utf16Be),
            other => Err(format!("不支持的目标编码: {other}")),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Gb18030 => "GB18030",
            Self::ShiftJis => "Shift-JIS",
            Self::Big5 => "Big5",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileConvertOutcome {
    pub source_encoding: String,
    pub output_path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub had_unmappable: bool,
}

pub fn detect_and_decode(bytes: &[u8]) -> Result<(String, String), String> {
    if bytes.is_empty() {
        return Ok((String::new(), "UTF-8 (empty)".to_string()));
    }

    // 1. Explicit BOM detection first.
    if bytes.starts_with(UTF8_BOM) {
        let rest = &bytes[UTF8_BOM.len()..];
        let text = std::str::from_utf8(rest)
            .map_err(|_| "检测到 UTF-8 BOM 但正文包含非法 UTF-8 字节".to_string())?;
        return Ok((text.to_string(), "UTF-8 (BOM)".to_string()));
    }
    if bytes.starts_with(UTF16LE_BOM) {
        let (cow, _, had_errors) = UTF_16LE.decode(&bytes[UTF16LE_BOM.len()..]);
        if had_errors {
            return Err("UTF-16LE 解码出现异常字符".to_string());
        }
        return Ok((cow.into_owned(), "UTF-16LE (BOM)".to_string()));
    }
    if bytes.starts_with(UTF16BE_BOM) {
        let (cow, _, had_errors) = UTF_16BE.decode(&bytes[UTF16BE_BOM.len()..]);
        if had_errors {
            return Err("UTF-16BE 解码出现异常字符".to_string());
        }
        return Ok((cow.into_owned(), "UTF-16BE (BOM)".to_string()));
    }

    // 2. Guard against accidentally dropped binary files (non-UTF-16 with NUL bytes).
    if bytes.contains(&0x00) {
        return Err("检测到 NUL 字节，疑似二进制文件或无 BOM UTF-16，已跳过以免损坏数据".to_string());
    }

    // 3. Strict UTF-8 check prevents short UTF-8 Chinese text from being misguessed.
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok((text.to_string(), "UTF-8".to_string()));
    }

    // 4. Statistical detection via chardetng.
    let mut detector = EncodingDetector::new();
    detector.feed(bytes, true);
    let guessed = detector.guess(None, true);
    let encoding = if guessed == encoding_rs::GBK {
        GB18030
    } else {
        guessed
    };
    let (cow, _, had_errors) = encoding.decode(bytes);
    let label = if had_errors {
        format!("{} (含替换字符)", encoding.name())
    } else {
        encoding.name().to_string()
    };
    Ok((cow.into_owned(), label))
}

pub fn encode_text(text: &str, target: TargetEncoding, write_utf8_bom: bool) -> (Vec<u8>, bool) {
    match target {
        TargetEncoding::Utf8 => {
            let mut out = Vec::with_capacity(text.len() + 3);
            if write_utf8_bom {
                out.extend_from_slice(UTF8_BOM);
            }
            out.extend_from_slice(text.as_bytes());
            (out, false)
        }
        TargetEncoding::Utf16Le => {
            let mut out = Vec::with_capacity(2 + text.len() * 2);
            out.extend_from_slice(UTF16LE_BOM);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            (out, false)
        }
        TargetEncoding::Utf16Be => {
            let mut out = Vec::with_capacity(2 + text.len() * 2);
            out.extend_from_slice(UTF16BE_BOM);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            (out, false)
        }
        TargetEncoding::Gb18030 => {
            let (cow, _, had_unmappable) = GB18030.encode(text);
            (cow.into_owned(), had_unmappable)
        }
        TargetEncoding::ShiftJis => {
            let (cow, _, had_unmappable) = SHIFT_JIS.encode(text);
            (cow.into_owned(), had_unmappable)
        }
        TargetEncoding::Big5 => {
            let (cow, _, had_unmappable) = BIG5.encode(text);
            (cow.into_owned(), had_unmappable)
        }
    }
}

fn write_bytes_atomic(dest: &Path, data: &[u8]) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| format!("无法确定目标父目录: {}", dest.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败: {e}"))?;

    let tmp = parent.join(format!(
        ".hz-enc-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));

    {
        let mut file = fs::File::create(&tmp).map_err(|e| format!("创建临时文件失败: {e}"))?;
        file.write_all(data)
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        let _ = file.sync_all();
    }

    match fs::rename(&tmp, dest) {
        Ok(()) => Ok(()),
        Err(_) => {
            if dest.exists() {
                let _ = fs::remove_file(dest);
            }
            if fs::rename(&tmp, dest).is_ok() {
                Ok(())
            } else {
                let copy_res = fs::copy(&tmp, dest);
                let _ = fs::remove_file(&tmp);
                copy_res
                    .map(|_| ())
                    .map_err(|e| format!("替换目标文件失败 {}: {e}", dest.display()))
            }
        }
    }
}

pub fn convert_file(
    src_path: &Path,
    target: TargetEncoding,
    write_utf8_bom: bool,
    output_dir: Option<&Path>,
    create_backup: bool,
) -> Result<FileConvertOutcome, String> {
    if !src_path.is_file() {
        return Err(format!("文件不存在: {}", src_path.display()));
    }

    let raw_bytes = fs::read(src_path).map_err(|e| format!("读取文件失败: {e}"))?;
    let (decoded, source_encoding) = detect_and_decode(&raw_bytes)?;
    let (encoded, had_unmappable) = encode_text(&decoded, target, write_utf8_bom);

    let (output_path, overwriting) = match output_dir {
        Some(dir) => {
            let file_name = src_path
                .file_name()
                .ok_or_else(|| format!("无效文件名: {}", src_path.display()))?;
            (dir.join(file_name), false)
        }
        None => (src_path.to_path_buf(), true),
    };

    let backup_path = if overwriting && create_backup {
        let mut bak_os = src_path.as_os_str().to_os_string();
        bak_os.push(".bak");
        let bak = PathBuf::from(bak_os);
        fs::copy(src_path, &bak).map_err(|e| format!("创建 .bak 备份失败: {e}"))?;
        Some(bak)
    } else {
        None
    };

    write_bytes_atomic(&output_path, &encoded)?;

    Ok(FileConvertOutcome {
        source_encoding,
        output_path,
        backup_path,
        had_unmappable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hz_sdk::TempDirGuard;

    #[test]
    fn detects_and_converts_all_supported_encodings() {
        let sample_zh = "你好，世界！Hangar Zero 文本编码转换测试。";
        let sample_jp = "こんにちは、世界！テスト文字列。";
        let sample_tc = "繁體中文測試：模組化桌面工具箱。";

        // UTF-8 with BOM
        let (utf8_bom, _) = encode_text(sample_zh, TargetEncoding::Utf8, true);
        assert!(utf8_bom.starts_with(UTF8_BOM));
        let (dec, label) = detect_and_decode(&utf8_bom).expect("utf8 bom");
        assert_eq!(dec, sample_zh);
        assert!(label.contains("BOM"));

        // GB18030
        let (gb, unmappable) = encode_text(sample_zh, TargetEncoding::Gb18030, false);
        assert!(!unmappable);
        let (dec, _) = detect_and_decode(&gb).expect("gb18030");
        assert_eq!(dec, sample_zh);

        // Shift-JIS
        let (sjis, unmappable) = encode_text(sample_jp, TargetEncoding::ShiftJis, false);
        assert!(!unmappable);
        let (dec, _) = detect_and_decode(&sjis).expect("shift_jis");
        assert_eq!(dec, sample_jp);

        // Big5
        let (big5, unmappable) = encode_text(sample_tc, TargetEncoding::Big5, false);
        assert!(!unmappable);
        let (dec, _) = detect_and_decode(&big5).expect("big5");
        assert_eq!(dec, sample_tc);

        // UTF-16LE
        let (u16le, _) = encode_text(sample_zh, TargetEncoding::Utf16Le, false);
        assert!(u16le.starts_with(UTF16LE_BOM));
        let (dec, label) = detect_and_decode(&u16le).expect("utf16le");
        assert_eq!(dec, sample_zh);
        assert_eq!(label, "UTF-16LE (BOM)");

        // UTF-16BE
        let (u16be, _) = encode_text(sample_zh, TargetEncoding::Utf16Be, false);
        assert!(u16be.starts_with(UTF16BE_BOM));
        let (dec, label) = detect_and_decode(&u16be).expect("utf16be");
        assert_eq!(dec, sample_zh);
        assert_eq!(label, "UTF-16BE (BOM)");
    }

    #[test]
    fn binary_guard_skips_nul_containing_bytes() {
        let err = detect_and_decode(&[0x41, 0x00, 0x42, 0x43]).expect_err("must reject binary");
        assert!(err.contains("二进制"));
    }

    #[test]
    fn convert_file_supports_backup_and_output_dir() {
        let tmp = TempDirGuard::new("enc-test").expect("tempdir");
        let src = tmp.path().join("gbk.txt");
        let (gb_bytes, _) = encode_text("中文测试内容", TargetEncoding::Gb18030, false);
        fs::write(&src, &gb_bytes).expect("write gbk");

        // Write to separate output dir
        let out_dir = tmp.path().join("out");
        let res = convert_file(&src, TargetEncoding::Utf8, false, Some(&out_dir), true)
            .expect("convert to out_dir");
        assert!(res.backup_path.is_none());
        assert_eq!(fs::read_to_string(&res.output_path).expect("read"), "中文测试内容");

        // Overwrite in place with .bak backup
        let res2 = convert_file(&src, TargetEncoding::Utf8, true, None, true)
            .expect("overwrite with backup");
        let bak = res2.backup_path.expect("backup path");
        assert_eq!(fs::read(&bak).expect("read bak"), gb_bytes);
        let written = fs::read(&src).expect("read overwritten");
        assert!(written.starts_with(UTF8_BOM));
        assert_eq!(&written[3..], "中文测试内容".as_bytes());
    }
}
