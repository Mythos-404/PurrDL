//! Torrent inspection without creating a session or contacting trackers.
use crate::error::{CoreError, CoreResult};
use crate::model::TaskFileSnapshot;
use crate::writer::sanitize_filename;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentFileEntry {
    pub index: usize,
    pub rel_path: String,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentPreview {
    pub name: String,
    pub info_hash: String,
    pub total_length: u64,
    pub files: Vec<TorrentFileEntry>,
}

impl TorrentPreview {
    pub(crate) fn snapshots(&self, selected: Option<&[usize]>) -> Vec<TaskFileSnapshot> {
        self.files
            .iter()
            .map(|file| TaskFileSnapshot {
                index: file.index,
                path: file.rel_path.clone(),
                length: file.length,
                completed_length: 0,
                selected: selected.is_none_or(|s| s.is_empty() || s.contains(&file.index)),
            })
            .collect()
    }
}

pub fn preview_torrent_bytes(bytes: &[u8]) -> CoreResult<TorrentPreview> {
    let parsed = librqbit::torrent_from_bytes(bytes)
        .map_err(|e| CoreError::InvalidUrl(format!("invalid .torrent file: {e}")))?;
    let info_hash = parsed.info_hash.as_string();
    let info = parsed.info.data;
    let name = info
        .name
        .as_ref()
        .and_then(|b| std::str::from_utf8(b.as_ref()).ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_filename)
        .unwrap_or_else(|| format!("torrent-{}", &info_hash[..12]));
    let files = match (info.length, info.files) {
        (Some(length), None) => vec![TorrentFileEntry {
            index: 1,
            rel_path: name.clone(),
            length,
        }],
        (None, Some(files)) if !files.is_empty() => files
            .into_iter()
            .enumerate()
            .map(|(i, file)| {
                let rel_path = file
                    .path
                    .iter()
                    .map(|s| String::from_utf8_lossy(s.as_ref()))
                    .collect::<Vec<_>>()
                    .join("/");
                TorrentFileEntry {
                    index: i + 1,
                    rel_path,
                    length: file.length,
                }
            })
            .collect(),
        _ => return Err(CoreError::InvalidUrl("invalid torrent file list".into())),
    };
    let total_length = files
        .iter()
        .try_fold(0u64, |sum, f| sum.checked_add(f.length))
        .ok_or_else(|| CoreError::InvalidUrl("torrent size overflow".into()))?;
    if info.piece_length == 0 || total_length.div_ceil(info.piece_length as u64) > u32::MAX as u64 {
        return Err(CoreError::InvalidUrl(
            "invalid torrent piece length or count".into(),
        ));
    }
    Ok(TorrentPreview {
        name,
        info_hash,
        total_length,
        files,
    })
}

pub fn parse_torrent_metadata(bytes: &[u8]) -> CoreResult<(String, Option<u64>, String)> {
    let preview = preview_torrent_bytes(bytes)?;
    Ok((preview.name, Some(preview.total_length), preview.info_hash))
}
