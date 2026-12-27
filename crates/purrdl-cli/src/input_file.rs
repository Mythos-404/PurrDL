use purrdl_core::ChecksumSpec;
use purrdl_core::format::parse_size;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadTarget {
    Uri(String),
    TorrentFile(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSpec {
    pub target: DownloadTarget,
    pub dir: Option<PathBuf>,
    pub out: Option<String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub splits: Option<u64>,
    pub checksum: Option<ChecksumSpec>,
    pub select_files: Option<Vec<usize>>,
    pub bt_trackers: Vec<String>,
    pub max_download_limit: Option<u64>,
}

impl TargetSpec {
    pub fn from_target(target: DownloadTarget) -> Self {
        Self {
            target,
            dir: None,
            out: None,
            referer: None,
            user_agent: None,
            headers: BTreeMap::new(),
            splits: None,
            checksum: None,
            select_files: None,
            bt_trackers: Vec::new(),
            max_download_limit: None,
        }
    }
}

pub fn resolve_targets(
    raw_targets: &[String],
    input_file: Option<&Path>,
) -> Result<Vec<TargetSpec>, String> {
    let mut specs = Vec::with_capacity(raw_targets.len());

    for raw in raw_targets {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        specs.push(TargetSpec::from_target(classify_target(trimmed)?));
    }

    if let Some(path) = input_file {
        let content = if path == Path::new("-") {
            let mut content = String::new();
            std::io::stdin()
                .read_to_string(&mut content)
                .map_err(|e| format!("无法从标准输入读取链接清单: {e}"))?;
            content
        } else {
            std::fs::read_to_string(path)
                .map_err(|e| format!("无法读取链接清单文件 {}: {e}", path.display()))?
        };
        parse_input_file_lines(&content, &mut specs)?;
    }

    Ok(specs)
}

fn parse_input_file_lines(content: &str, out: &mut Vec<TargetSpec>) -> Result<(), String> {
    let mut current: Option<TargetSpec> = None;

    for (line, raw_line) in content.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Indented `key=value` lines attach per-URL options to the preceding target (aria2 style).
        let is_indented = raw_line.starts_with(' ') || raw_line.starts_with('\t');
        if is_indented
            && let Some((k, v)) = trimmed.split_once('=')
            && let Some(ref mut spec) = current
        {
            apply_indented_option(spec, k.trim(), v.trim())
                .map_err(|e| format!("清单第 {} 行 ({}): {e}", line + 1, k.trim()))?;
            continue;
        }

        if let Some(prev) = current.take() {
            out.push(prev);
        }
        current = Some(TargetSpec::from_target(classify_target(trimmed)?));
    }

    if let Some(last) = current {
        out.push(last);
    }

    Ok(())
}

fn apply_indented_option(spec: &mut TargetSpec, key: &str, value: &str) -> Result<(), String> {
    match key.to_ascii_lowercase().as_str() {
        "checksum" => spec.checksum = Some(ChecksumSpec::parse(value)?),
        "select-file" => spec.select_files = Some(parse_select_file_ranges(value)?),
        "bt-tracker" => spec.bt_trackers.extend(split_tracker_list(value)),
        "max-download-limit" => spec.max_download_limit = Some(parse_size(value)?),
        _ if value.is_empty() => {}
        "dir" => spec.dir = Some(PathBuf::from(value)),
        "out" => spec.out = Some(value.to_string()),
        "referer" => spec.referer = Some(value.to_string()),
        "user-agent" => spec.user_agent = Some(value.to_string()),
        "header" => {
            let (name, val) = parse_header_line(value)?;
            spec.headers.insert(name, val);
        }
        "split" | "splits" => {
            if let Ok(n) = value.parse::<u64>() {
                spec.splits = Some(n.clamp(1, 32));
            }
        }
        // Ignore unknown aria2-only per-URL directives so mixed input files work smoothly.
        _ => {}
    }
    Ok(())
}

pub fn parse_select_file_ranges(raw: &str) -> Result<Vec<usize>, String> {
    fn index(s: &str) -> Result<usize, String> {
        let s = s.trim();
        s.parse::<usize>()
            .ok()
            .filter(|&i| i > 0 && s.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| format!("无效的文件序号 '{s}'（应为从 1 开始的正整数，例如 1,3-5）"))
    }

    let mut ranges = Vec::new();
    for token in raw.split(',') {
        let (start, end) = match token.split_once('-') {
            Some((start, end)) => (index(start)?, index(end)?),
            None => {
                let i = index(token)?;
                (i, i)
            }
        };
        if start > end {
            return Err(format!("文件序号范围 '{token}' 的起点不能大于终点"));
        }
        ranges.push((start, end));
    }

    // Expand only the unseen part of each range and bound allocations for untrusted manifests.
    const MAX_SELECTED: usize = 1_000_000;
    ranges.sort_unstable();
    let mut files = Vec::new();
    let mut last = 0;
    for (start, end) in ranges {
        if end > last {
            let start = start.max(last + 1);
            if end - start >= MAX_SELECTED - files.len() {
                return Err(format!("一次最多可选择 {MAX_SELECTED} 个文件"));
            }
            files.extend(start..=end);
            last = end;
        }
    }
    Ok(files)
}

pub fn split_tracker_list(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn classify_target(raw: &str) -> Result<DownloadTarget, String> {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("magnet:")
    {
        return Ok(DownloadTarget::Uri(raw.to_string()));
    }

    let path = PathBuf::from(raw);
    let is_torrent_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("torrent"));

    if is_torrent_ext {
        if !path.is_file() {
            return Err(format!("找不到本地种子文件: {}", path.display()));
        }
        return Ok(DownloadTarget::TorrentFile(path));
    }

    Err(format!(
        "不支持的下载目标 '{raw}'（仅支持 http://、https://、magnet:? 或本地 .torrent 文件）"
    ))
}

pub fn parse_headers(
    raw_headers: &[String],
    cookie: Option<&str>,
) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for line in raw_headers {
        let (name, val) = parse_header_line(line)?;
        map.insert(name, val);
    }
    if let Some(c) = cookie.map(str::trim).filter(|s| !s.is_empty()) {
        map.entry("Cookie".to_string())
            .and_modify(|existing| {
                if !existing.is_empty() {
                    existing.push_str("; ");
                }
                existing.push_str(c);
            })
            .or_insert_with(|| c.to_string());
    }
    Ok(map)
}

fn parse_header_line(line: &str) -> Result<(String, String), String> {
    let Some((k, v)) = line.split_once(':') else {
        return Err(format!("无效请求头 '{line}'（格式应为 \"Name: Value\"）"));
    };
    let key = k.trim();
    let val = v.trim();
    if key.is_empty() {
        return Err(format!("请求头名称不能为空: '{line}'"));
    }
    Ok((key.to_string(), val.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_checksum_aliases_separators_and_bare_hex() {
        for (canonical, aliases, length) in [
            ("sha-256", &["sha-256", "sha256"][..], 64),
            ("sha-1", &["sha-1", "sha1"][..], 40),
            ("md5", &["md5"][..], 32),
        ] {
            let hex = "aF04".repeat(length / 4);
            let expected = format!("{canonical}={}", hex.to_ascii_lowercase());
            assert_eq!(
                ChecksumSpec::parse(&hex).unwrap().to_aria2_string(),
                expected
            );
            for alias in aliases {
                for separator in ['=', ':'] {
                    let raw = format!(" {alias}{separator}{hex} ");
                    assert_eq!(
                        ChecksumSpec::parse(&raw).unwrap().to_aria2_string(),
                        expected
                    );
                    assert_eq!(
                        ChecksumSpec::parse(&raw.to_uppercase())
                            .unwrap()
                            .to_aria2_string(),
                        expected
                    );
                }
                assert!(ChecksumSpec::parse(&format!("{alias}=0{hex}")).is_err());
                assert!(ChecksumSpec::parse(&format!("{alias}:x{}", &hex[1..])).is_err());
            }
        }
    }

    #[test]
    fn rejects_invalid_checksums() {
        for raw in [
            "",
            "1234",
            "sha256:",
            &"x".repeat(64),
            &"f".repeat(31),
            &format!("sha512={}", "a".repeat(64)),
            &format!("sha1={}", "b".repeat(32)),
        ] {
            assert!(ChecksumSpec::parse(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn parses_one_based_file_indices_in_order_without_duplicates() {
        assert_eq!(parse_select_file_ranges("1").unwrap(), vec![1]);
        assert_eq!(
            parse_select_file_ranges("1,3-5,4").unwrap(),
            vec![1, 3, 4, 5]
        );
        assert_eq!(
            parse_select_file_ranges(" 5-8, 3, 1, 6-7,3-3 ").unwrap(),
            vec![1, 3, 5, 6, 7, 8]
        );
        for raw in [
            "",
            "0",
            "0-2",
            "5-2",
            "abc",
            ",1",
            "1,",
            "1,,3",
            "1-",
            "1-2-3",
            "-1",
            "1-9999999999",
        ] {
            assert!(parse_select_file_ranges(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn parses_per_target_integrity_selection_trackers_and_limit() {
        let mut targets = Vec::new();
        let content = format!(
            "https://example.com/1.bin\n  checksum=SHA256:{}\n\tselect-file=5,2-4,2\n  bt-tracker= udp://a, ,https://b  udp://c\n  bt-tracker=udp://d\n  max-download-limit=1.5M\nhttps://example.com/2.bin\n",
            "A".repeat(64)
        );
        parse_input_file_lines(&content, &mut targets).unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(
            targets[0]
                .checksum
                .as_ref()
                .map(ChecksumSpec::to_aria2_string),
            Some(format!("sha-256={}", "a".repeat(64)))
        );
        assert_eq!(targets[0].select_files, Some(vec![2, 3, 4, 5]));
        assert_eq!(
            targets[0].bt_trackers,
            ["udp://a", "https://b", "udp://c", "udp://d"]
        );
        assert_eq!(targets[0].max_download_limit, Some(1_572_864));
        assert_eq!(
            targets[1],
            TargetSpec::from_target(DownloadTarget::Uri("https://example.com/2.bin".into()))
        );
    }

    #[test]
    fn malformed_directives_report_the_line_and_option() {
        for option in [
            "checksum=",
            "checksum=abc",
            "select-file=",
            "select-file=0",
            "max-download-limit=-2",
        ] {
            let content = format!("http://example.com/a\n  {option}\n");
            let err = parse_input_file_lines(&content, &mut Vec::new()).unwrap_err();
            assert!(
                err.contains("第 2 行") && err.contains(option.split_once('=').unwrap().0),
                "{err}"
            );
        }
    }

    #[test]
    fn classifies_http_magnet_and_torrent() {
        assert_eq!(
            classify_target("https://example.com/a.zip").unwrap(),
            DownloadTarget::Uri("https://example.com/a.zip".into())
        );
        assert_eq!(
            classify_target("magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862")
                .unwrap(),
            DownloadTarget::Uri(
                "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862".into()
            )
        );
        assert!(classify_target("ftp://example.com/file.bin").is_err());
        assert!(classify_target("missing.torrent").is_err());

        let tmp = tempfile::tempdir().unwrap();
        let tor = tmp.path().join("sample.torrent");
        std::fs::write(&tor, b"dummy").unwrap();
        assert_eq!(
            classify_target(tor.to_str().unwrap()).unwrap(),
            DownloadTarget::TorrentFile(tor)
        );
    }

    #[test]
    fn parses_plain_and_aria2_indented_input_files_and_cookies() {
        let tmp = tempfile::tempdir().unwrap();
        let list_path = tmp.path().join("urls.txt");
        std::fs::write(
            &list_path,
            "# scoop-style manifest\n\nhttps://example.com/1.bin\n    dir=D:\\Scoop\\cache\n    out=app#1.0#file1.bin\n    referer=https://example.com/\n    header=X-Token: abc\nhttps://example.com/2.bin\n\tout=file2.bin\n\tsplits=8\n",
        )
        .unwrap();

        let targets = resolve_targets(&[], Some(&list_path)).unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].dir, Some(PathBuf::from(r"D:\Scoop\cache")));
        assert_eq!(targets[0].out.as_deref(), Some("app#1.0#file1.bin"));
        assert_eq!(targets[0].referer.as_deref(), Some("https://example.com/"));
        assert_eq!(
            targets[0].headers.get("X-Token").map(String::as_str),
            Some("abc")
        );
        assert_eq!(targets[1].out.as_deref(), Some("file2.bin"));
        assert_eq!(targets[1].splits, Some(8));

        let headers = parse_headers(
            &["Cookie: a=1".into(), "Authorization: Bearer xyz".into()],
            Some("b=2"),
        )
        .unwrap();
        assert_eq!(headers.get("Cookie").map(String::as_str), Some("a=1; b=2"));
        assert!(parse_headers(&["InvalidHeaderNoColon".into()], None).is_err());
    }
}
