use super::*;
use crate::{ChecksumSpec, EngineHandle, TaskId, TaskOptions, TaskStatus};
use sha1::{Digest, Sha1};
use tempfile::TempDir;

const V1: &str = "cab507494d02ebb1178b38f2e9d7be299c86b862";
const V2: &str = "caf1e1c30e81cb361b9ee167c4aa64228a7fa4fa9f6105232b28ad099f3a302e";

#[test]
fn magnet_detection_and_metadata_parsing() {
    assert!(is_magnet_url("magnet:?xt=urn:btih:abc"));
    assert!(is_magnet_url("MAGNET:?xt=urn:btih:abc"));
    assert!(!is_magnet_url("https://example.com/file.iso"));
    let (name, hash) =
        parse_magnet_metadata(&format!("magnet:?xt=urn:btih:{V1}&dn=Ubuntu%20ISO")).unwrap();
    assert_eq!(hash, V1);
    assert_eq!(name, "Ubuntu ISO");
    let (name, hash) = parse_magnet_metadata(&format!("magnet:?xt=urn:btih:{V1}")).unwrap();
    assert_eq!(hash, V1);
    assert_eq!(name, "magnet-cab507494d02");
    let v2 = format!("magnet:?xt=urn:btmh:1220{V2}");
    assert_eq!(parse_magnet_metadata(&v2).unwrap().1, V2);
    assert_eq!(
        parse_magnet_metadata(&format!("{v2}&xt=urn:btih:{V1}"))
            .unwrap()
            .1,
        V1
    );
    assert!(parse_magnet_metadata("magnet:?dn=broken").is_err());
}

fn single() -> Vec<u8> {
    let mut bytes =
        b"d4:infod6:lengthi1234e4:name8:test.bin12:piece lengthi16384e6:pieces20:".to_vec();
    bytes.extend_from_slice(&Sha1::digest([42; 1234]));
    bytes.extend_from_slice(b"ee");
    bytes
}

fn multi() -> Vec<u8> {
    let mut bytes = b"d4:infod5:filesld6:lengthi16384e4:pathl3:sub5:a.bineed6:lengthi16384e4:pathl5:b.bineee4:name4:pack12:piece lengthi16384e6:pieces40:".to_vec();
    for byte in [1, 2] {
        bytes.extend_from_slice(&Sha1::digest([byte; 16384]));
    }
    bytes.extend_from_slice(b"ee");
    bytes
}

#[test]
fn torrent_bytes_metadata_parsing() {
    let (name, total, hash) = parse_torrent_metadata(&single()).unwrap();
    assert_eq!(name, "test.bin");
    assert_eq!(total, Some(1234));
    assert_eq!(hash.len(), 40);
    assert!(parse_torrent_metadata(b"not-a-torrent").is_err());
    let single = preview_torrent_bytes(&single()).unwrap();
    assert_eq!(
        single.files,
        vec![TorrentFileEntry {
            index: 1,
            rel_path: name,
            length: 1234
        }]
    );
    let multi = preview_torrent_bytes(&multi()).unwrap();
    assert_eq!(multi.name, "pack");
    assert_eq!(multi.total_length, 32768);
    assert_eq!(multi.files.len(), 2);
    assert_eq!(multi.files[0].rel_path, "sub/a.bin");
    assert_eq!(multi.files[1].index, 2);
    assert_eq!(multi.files[1].length, 16384);
    assert_eq!(
        merge_trackers(&[" one ".into(), "".into()], &["one".into(), "two".into()]),
        ["one", "two"]
    );
}

#[test]
fn bt_manager_starts_lazily_without_session() {
    assert!(!BtManager::default().is_session_running());
}

async fn wait_for(engine: &EngineHandle, id: &TaskId, status: TaskStatus) -> crate::TaskSnapshot {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let snap = engine.get_task(id).unwrap();
            assert_ne!(snap.status, TaskStatus::Error, "{:?}", snap.error_message);
            if snap.status == status {
                return snap;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("torrent status timed out")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn paused_torrent_is_never_restarted_by_a_warm_or_cold_session() {
    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("bt.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    engine
        .update_config(AppConfig {
            download_dir: tmp.path().to_owned(),
            bt_enable_dht: false,
            max_retries: 0,
            ..Default::default()
        })
        .unwrap();
    let manager = &engine.inner.bt_manager;
    let first = engine
        .add_torrent(single(), TaskOptions::default())
        .unwrap();
    let hash = preview_torrent_bytes(&single()).unwrap().info_hash;
    let bits = manager.resume_dir.join(format!("{hash}.bitv"));
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if manager.is_session_running() {
                let session = manager
                    .acquire_session(&engine.get_config(), tmp.path())
                    .await
                    .unwrap();
                if session.with_torrents(|ts| ts.map(|(_, t)| t.live()).any(|live| live.is_some()))
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("first torrent did not start");
    engine.pause(&first).unwrap();
    wait_for(&engine, &first, TaskStatus::Paused).await;
    assert!(bits.is_file());

    // Supply only the selected second file locally. No external peer or tracker is required.
    std::fs::write(tmp.path().join("b.bin"), [2; 16384]).unwrap();
    for cold in [false, true] {
        if cold {
            manager.shutdown().await;
            assert!(bits.exists());
            // Simulate a crash leaving a live entry in rqbit's own queue.
            let manifest = manager.resume_dir.join("session.json");
            let mut json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
            for entry in json["torrents"].as_object_mut().unwrap().values_mut() {
                entry["is_paused"] = false.into();
            }
            std::fs::write(manifest, serde_json::to_vec(&json).unwrap()).unwrap();
        }
        let second = engine
            .add_torrent(
                multi(),
                TaskOptions {
                    selected_files: Some(vec![2]),
                    ..Default::default()
                },
            )
            .unwrap();
        let done = wait_for(&engine, &second, TaskStatus::Complete).await;
        assert_eq!(done.files.len(), 2);
        assert!(!done.files[0].selected);
        assert_eq!(done.files[0].path, "sub/a.bin");
        assert!(done.files[1].selected);
        assert_eq!(done.files[1].completed_length, 16384);
        assert_eq!(engine.get_task(&first).unwrap().status, TaskStatus::Paused);
        let session = manager
            .acquire_session(&engine.get_config(), tmp.path())
            .await
            .unwrap();
        let states =
            session.with_torrents(|iter| iter.map(|(_, t)| t.is_paused()).collect::<Vec<_>>());
        assert_eq!(states, if cold { vec![] } else { vec![true] });
        assert!(bits.exists());
    }
    engine.remove(&first, false).unwrap();
    let resume_dir = engine.inner.bt_manager.resume_dir.clone();
    engine.shutdown_and_wait().await;
    let _ = std::fs::remove_dir_all(&resume_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completed_single_torrent_runs_explicit_checksum() {
    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("check.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    engine
        .update_config(AppConfig {
            bt_enable_dht: false,
            max_retries: 0,
            download_dir: tmp.path().to_owned(),
            ..Default::default()
        })
        .unwrap();
    std::fs::write(tmp.path().join("test.bin"), [42; 1234]).unwrap();
    let checksum = ChecksumSpec::parse(&format!("{:x}", sha2::Sha256::digest([42; 1234]))).unwrap();
    let id = engine
        .add_torrent(
            single(),
            TaskOptions {
                checksum: Some(checksum),
                ..Default::default()
            },
        )
        .unwrap();
    let done = wait_for(&engine, &id, TaskStatus::Complete).await;
    assert_eq!(done.checksum_verified, Some(true));
    let resume_dir = engine.inner.bt_manager.resume_dir.clone();
    engine.shutdown_and_wait().await;
    let _ = std::fs::remove_dir_all(&resume_dir);
}
