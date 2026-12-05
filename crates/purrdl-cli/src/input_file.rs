use purrdl_core::bt::is_magnet_url;
use std::collections::BTreeMap;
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
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("无法读取链接清单文件 {}: {e}", path.display()))?;
        parse_input_file_lines(&content, &mut specs)?;
    }

    Ok(specs)
}

fn parse_input_file_lines(content: &str, out: &mut Vec<TargetSpec>) -> Result<(), String> {
    let mut current: Option<TargetSpec> = None;

    for raw_line in content.lines() {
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
            apply_indented_option(spec, k.trim(), v.trim())?;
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
    if value.is_empty() {
        return Ok(());
    }
    match key.to_ascii_lowercase().as_str() {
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

pub fn classify_target(raw: &str) -> Result<DownloadTarget, String> {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || is_magnet_url(raw) {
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
