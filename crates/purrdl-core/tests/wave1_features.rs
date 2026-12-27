use purrdl_core::worker::MirrorPool;
use purrdl_core::{
    AppConfig, CancelReason, CategoryRule, ChecksumAlgo, ChecksumSpec, CoreError, EngineSnapshot,
    PostCompleteAction, TaskRecord, ensure_disk_space, query_available_disk_space,
    verify_file_checksum,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::watch;

const ABC: [(ChecksumAlgo, &str); 3] = [
    (
        ChecksumAlgo::Sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    ),
    (
        ChecksumAlgo::Sha1,
        "a9993e364706816aba3e25717850c26c9cd0d89d",
    ),
    (ChecksumAlgo::Md5, "900150983cd24fb0d6963f7d28e17f72"),
];

#[test]
fn checksum_formats_and_validation() {
    for (algo, hex) in ABC {
        let expected = ChecksumSpec {
            algo,
            digest_hex: hex.into(),
        };
        assert_eq!(ChecksumSpec::parse(hex).unwrap(), expected);
        assert_eq!(expected.to_aria2_string(), format!("{algo}={hex}"));
        for name in [algo.to_string(), algo.to_string().replace('-', "")] {
            for separator in ['=', ':'] {
                let raw = format!("{name}{separator}{hex}").to_ascii_uppercase();
                assert_eq!(ChecksumSpec::parse(&raw).unwrap(), expected);
            }
        }
    }
    for bad in [
        "",
        "1234",
        "sha-1=",
        "z00150983cd24fb0d6963f7d28e17f72",
        "sha512=900150983cd24fb0d6963f7d28e17f72",
        "sha256:900150983cd24fb0d6963f7d28e17f72",
    ] {
        assert!(ChecksumSpec::parse(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn checksum_streams_all_algorithms_and_honors_cancellation() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("file");
    std::fs::write(&path, b"abc").unwrap();
    let (tx, rx) = watch::channel(CancelReason::None);
    for (_, hex) in ABC {
        verify_file_checksum(&path, &ChecksumSpec::parse(hex).unwrap(), &rx)
            .await
            .unwrap();
    }
    let spec = ChecksumSpec::parse(&"0".repeat(64)).unwrap();
    assert!(matches!(verify_file_checksum(&path, &spec, &rx).await,
        Err(CoreError::ChecksumMismatch { algo, expected, actual }) if algo == "sha-256" && expected == spec.digest_hex && actual == ABC[0].1));
    tx.send(CancelReason::Pause).unwrap();
    assert!(matches!(
        verify_file_checksum(&path, &spec, &rx).await,
        Err(CoreError::Cancelled)
    ));
}

#[test]
fn disk_check_uses_existing_ancestor_and_only_missing_bytes() {
    let tmp = TempDir::new().unwrap();
    let nested = tmp.path().join("not-created").join("yet");
    assert!(query_available_disk_space(&nested).unwrap() > 0);
    assert!(!nested.exists());
    ensure_disk_space(&nested, 100, 30).unwrap();
    ensure_disk_space(&nested, 100, u64::MAX).unwrap();
    ensure_disk_space(&nested, u64::MAX, u64::MAX - 1).unwrap();
    assert!(matches!(ensure_disk_space(&nested, u64::MAX, 17),
        Err(CoreError::InsufficientDiskSpace { required, available, path }) if required == u64::MAX - 17 && available < required && path == nested.display().to_string()));
}

#[test]
fn categorization_respects_explicit_paths_and_compound_extensions() {
    let root = PathBuf::from("downloads");
    let mut cfg = AppConfig {
        download_dir: root.clone(),
        ..Default::default()
    };
    assert_eq!(cfg.resolve_download_dir(None, "a.zip"), root);
    cfg.auto_categorize = true;
    for (name, folder) in [
        ("a.ZiP", "Archives"),
        ("a.tar.xz", "Archives"),
        ("a.tar.ZST", "Archives"),
        ("a.msi", "Programs"),
        ("a.MKV", "Videos"),
        ("a.flac", "Music"),
        ("a.epub", "Documents"),
    ] {
        assert_eq!(cfg.resolve_download_dir(None, name), root.join(folder));
    }
    assert_eq!(
        cfg.resolve_download_dir(Some(Path::new("override")), "a.gz"),
        Path::new("override")
    );
    assert_eq!(cfg.resolve_download_dir(None, "no_extension"), root);
    cfg.category_rules[0].extensions = vec!["TAR".into()];
    assert_eq!(
        cfg.resolve_download_dir(Some(Path::new("")), "a.tar.gz"),
        root.join("Archives")
    );
    let cfg = AppConfig {
        category_rules: Vec::new(),
        max_retries: 99,
        retry_wait_secs: 99,
        schedule_start_minute: 1440,
        schedule_end_minute: 1441,
        ..cfg
    }
    .normalized();
    assert_eq!(cfg.category_rules, CategoryRule::default_rules());
    assert_eq!((cfg.max_retries, cfg.retry_wait_secs), (20, 60));
    assert_eq!(
        (cfg.schedule_start_minute, cfg.schedule_end_minute),
        (1439, 1439)
    );
}

#[test]
fn scheduled_limit_includes_start_excludes_end_and_wraps() {
    let mut cfg = AppConfig {
        max_overall_download_limit: 900,
        schedule_download_limit: 100,
        ..Default::default()
    };
    assert_eq!(cfg.effective_download_limit_at(540), 900);
    cfg.schedule_limit_enabled = true;
    for (time, limit) in [(539, 900), (540, 100), (1079, 100), (1080, 900)] {
        assert_eq!(cfg.effective_download_limit_at(time), limit);
    }
    cfg.schedule_start_minute = 1320;
    cfg.schedule_end_minute = 300;
    for (time, limit) in [
        (1319, 900),
        (1320, 100),
        (1439, 100),
        (0, 100),
        (299, 100),
        (300, 900),
    ] {
        assert_eq!(cfg.effective_download_limit_at(time), limit);
    }
    cfg.schedule_end_minute = 1320;
    assert!((0..1440).all(|time| cfg.effective_download_limit_at(time) == 100));
}

#[test]
fn legacy_records_config_and_snapshots_deserialize_with_defaults() {
    let legacy = json!({
        "id":"0000000000000001", "urls":["http://localhost/old"], "dir":"tmp", "filename":"old",
        "status":"paused", "total_length":12, "completed_length":0, "supports_range":true,
        "segments":[], "options":{}, "created_at_ms":42, "updated_at_ms":42
    });
    let record: TaskRecord = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(record.queue_order, 0);
    assert!(!record.allow_etag_mismatch_on_resume);
    assert!(record.options.checksum.is_none() && record.options.selected_files.is_none());
    assert!(record.files.is_empty() && record.options.bt_trackers.is_empty());
    let mut task = legacy;
    for (k, v) in [
        ("target_path", json!("tmp/old")),
        ("download_speed", json!(0)),
        ("connections", json!(0)),
        ("progress", json!(0.0)),
    ] {
        task[k] = v;
    }
    let snapshot: EngineSnapshot = serde_json::from_value(json!({
        "config": { "max_concurrent_downloads": 7 }, "tasks":[task],
        "stats": {"download_speed":0,"upload_speed":0,"num_active":0,"num_waiting":1,"num_stopped":0,"num_stopped_total":0}
    })).unwrap();
    assert_eq!(snapshot.config.max_concurrent_downloads, 7);
    assert_eq!(
        (snapshot.config.max_retries, snapshot.config.retry_wait_secs),
        (3, 3)
    );
    assert_eq!(
        (
            snapshot.config.schedule_start_minute,
            snapshot.config.schedule_end_minute
        ),
        (540, 1080)
    );
    assert_eq!(
        snapshot.config.category_rules,
        CategoryRule::default_rules()
    );
    assert_eq!(snapshot.post_complete_action, PostCompleteAction::None);
    assert!(!snapshot.tasks[0].verifying);
    assert_eq!(snapshot.tasks[0].checksum_verified, None);
}

#[test]
fn mirror_edits_keep_in_flight_worker_ids_stable() {
    let pool = MirrorPool::new(vec!["a".into(), "b".into()]);
    pool.update_url(0, "redirected".into());
    let (first, url) = pool.acquire(None);
    assert_eq!(url, "redirected");
    let (second, _) = pool.acquire(None);
    assert_eq!(
        pool.modify_uris(&["a".into()], &["c".into()], Some(0)),
        (1, 1)
    );
    pool.report_failure(first);
    pool.release(first);
    pool.report_throughput(second, 5000, Duration::from_millis(500));
    let snap = pool.snapshot();
    assert_eq!(snap[0].url, "c");
    assert!(!snap[0].in_cooldown);
    assert_eq!(snap[1].active_workers, 1);
    assert_eq!(snap[1].total_bytes, 5000);
    assert_eq!(snap[1].ewma_bps, 10000);
    pool.release(second);
    pool.report_failure(second);
    assert!(pool.snapshot()[1].in_cooldown);
    assert_eq!(
        pool.modify_uris(&["b".into(), "c".into()], &[], None),
        (1, 0)
    );
    assert_eq!(pool.mirror_count(), 1);
}
