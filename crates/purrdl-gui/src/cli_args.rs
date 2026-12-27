//! Desktop launch arguments, shared by the shell, daemon and UI process.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use gpui_kit::http_client::Url; // GPUI re-exports url::Url.
use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuiCliArgs {
    pub is_ui_mode: bool,
    pub open_new_dialog: bool,
    pub force_minimized: bool,
    pub targets: Vec<String>,
}

impl GuiCliArgs {
    pub fn from_env() -> Self {
        Self::parse_from(
            std::env::args_os()
                .skip(1)
                .filter_map(|arg| arg.into_string().ok()),
        )
    }

    /// Takes arguments without argv[0]. Resolve local paths in the launching process,
    /// not in the daemon (which may have started at login in another directory).
    pub fn parse_from<I: IntoIterator<Item = String>>(iter: I) -> Self {
        let mut args = Self::default();
        let mut iter = iter.into_iter().peekable();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--ui" => args.is_ui_mode = true,
                "--new-task" => args.open_new_dialog = true,
                "--minimized" => args.force_minimized = true,
                "--" => {
                    args.targets.extend(iter.filter_map(|s| resolve_target(&s)));
                    break;
                }
                "--targets-b64" => {
                    if let Some(value) = iter.next_if(|s| !s.starts_with("--"))
                        && let Ok(bytes) = URL_SAFE_NO_PAD
                            .decode(&value)
                            .or_else(|_| STANDARD.decode(&value))
                        && let Ok(values) = serde_json::from_slice::<Vec<String>>(&bytes)
                    {
                        args.targets
                            .extend(values.iter().filter_map(|s| resolve_target(s)));
                    }
                }
                _ if arg.starts_with('-') => {}
                _ => args.targets.extend(resolve_target(&arg)),
            }
        }
        args
    }

    pub fn encode_targets_b64(targets: &[String]) -> Option<String> {
        if targets.is_empty() {
            return None;
        }
        Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(targets).ok()?))
    }
}

fn resolve_target(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let s = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'')?.strip_suffix('\''))
        .unwrap_or(raw)
        .trim();
    if s.is_empty() || s.contains(['\0', '\r', '\n']) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if ["http://", "https://", "magnet:?"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return Some(s.to_owned());
    }
    let path = if lower.starts_with("file://") {
        Url::parse(s)
            .ok()
            .and_then(|url| url.to_file_path().ok())
            .unwrap_or_else(|| PathBuf::from(&s["file://".len()..]))
    } else if lower.ends_with(".torrent") && !s.contains("://") {
        PathBuf::from(s)
    } else {
        return None;
    };
    if path.as_os_str().is_empty() {
        return None;
    }
    let absolute = std::path::absolute(path).ok()?;
    let path = absolute.to_str()?;
    (!path.contains(['\0', '\r', '\n'])).then(|| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn parse(args: &[&str]) -> GuiCliArgs {
        GuiCliArgs::parse_from(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn options_and_positional_targets_preserve_order_and_case() {
        let args = parse(&[
            "--new-task",
            " http://example.com/A ",
            "--ui",
            "--unknown",
            "--minimized",
            "\"https://example.com/b.torrent\"",
            " magnet:?xt=urn:btih:ABC&dn=猫 ",
        ]);
        assert!(args.is_ui_mode && args.open_new_dialog && args.force_minimized);
        assert_eq!(
            args.targets,
            [
                "http://example.com/A",
                "https://example.com/b.torrent",
                "magnet:?xt=urn:btih:ABC&dn=猫"
            ]
        );
    }

    #[test]
    fn separator_stops_option_parsing_and_allows_dash_paths() {
        let args = parse(&[
            "--ignored.torrent",
            "--",
            "--ui",
            "--minimized",
            "--new-task",
            "-file.torrent",
        ]);
        assert_eq!(
            args,
            GuiCliArgs {
                targets: vec![
                    std::env::current_dir()
                        .unwrap()
                        .join("-file.torrent")
                        .display()
                        .to_string()
                ],
                ..Default::default()
            }
        );
    }

    #[test]
    fn relative_and_quoted_paths_are_absolute_without_needing_to_exist() {
        let args = parse(&["\"./downloads/File Name.TORRENT\"", "'ubuntu.torrent'"]);
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            Path::new(&args.targets[0]),
            cwd.join("downloads").join("File Name.TORRENT")
        );
        assert_eq!(Path::new(&args.targets[1]), cwd.join("ubuntu.torrent"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_and_file_urls() {
        let args = parse(&[
            r".\ubuntu.torrent",
            r#""C:\Downloads\a.torrent""#,
            "file:///C:/My%20Files/a.torrent",
        ]);
        assert_eq!(
            Path::new(&args.targets[0]),
            std::env::current_dir().unwrap().join("ubuntu.torrent")
        );
        assert_eq!(
            args.targets[1..],
            [r"C:\Downloads\a.torrent", r"C:\My Files\a.torrent"]
        );
    }

    #[test]
    fn file_urls_decode_unicode_and_percent_escapes() {
        let path = std::env::current_dir().unwrap().join("猫 #1.torrent");
        let url = Url::from_file_path(&path).unwrap();
        assert_eq!(parse(&[url.as_str()]).targets, [path.display().to_string()]);
    }

    #[test]
    fn encoded_targets_round_trip_with_both_alphabets() {
        assert_eq!(GuiCliArgs::encode_targets_b64(&[]), None);
        let targets = parse(&[
            "https://example.org/???>",
            "magnet:?dn=猫",
            "新 文件.torrent",
        ])
        .targets;
        let encoded = GuiCliArgs::encode_targets_b64(&targets).unwrap();
        assert!(!encoded.contains(['+', '/', '=']));
        assert_eq!(parse(&["--ui", "--targets-b64", &encoded]).targets, targets);
        let standard = STANDARD.encode(serde_json::to_vec(&targets).unwrap());
        let args = parse(&["https://first", "--targets-b64", &standard, "https://last"]);
        assert_eq!(&args.targets[1..4], &targets);
        assert_eq!(args.targets[4], "https://last");
    }

    #[test]
    fn invalid_input_is_ignored_without_losing_switches() {
        let wrong_type = STANDARD.encode(br#"[1,true]"#);
        let args = parse(&[
            "",
            "readme.txt",
            "ftp://example.com/a.torrent",
            "https://a\nb",
            "--targets-b64",
            "!",
            "--targets-b64",
            &wrong_type,
            "--targets-b64",
            "--new-task",
            "--targets-b64",
        ]);
        assert_eq!(
            args,
            GuiCliArgs {
                open_new_dialog: true,
                ..Default::default()
            }
        );
    }
}
