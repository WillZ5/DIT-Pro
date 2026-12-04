//! End-to-end offload tests using synthetic camera cards and destination folders.
//! Each invocation owns its source, destinations, app data, and SQLite database.

use app_lib::checkpoint;
use app_lib::db;
use app_lib::mhl::verifier::{verify_mhl_path, MhlVerifyOptions};
use app_lib::workflow::{OffloadConfig, OffloadEvent, OffloadWorkflow};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;
use tokio::sync::mpsc;

async fn verify_synthetic_offload(file_count: usize, destination_count: usize) {
    let workspace = tempdir().unwrap();
    let source = workspace.path().join("Camera A");
    let app_data = workspace.path().join("app-data");
    fs::create_dir(&app_data).unwrap();
    let db_path = app_data.join("test.sqlite");
    let db = Arc::new(Mutex::new(
        db::init_database(db_path.to_str().unwrap()).unwrap(),
    ));

    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    let sizes = [0, 237, 4097, 65535, 1024 * 1024 + 13];
    for index in 0..file_count {
        let relative = format!("DCIM/机位 {}/CLIP_{index:04}.RW2", index % 3);
        let path = source.join(&relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let size = sizes[index % sizes.len()];
        let data: Vec<u8> = (0..size).map(|offset| (index + offset) as u8).collect();
        fs::write(&path, &data).unwrap();
        files.push((relative, Sha256::digest(&data)));
        total_bytes += size as u64;
    }

    let destinations: Vec<_> = (0..destination_count)
        .map(|index| {
            let path = workspace.path().join(format!("Shuttle {index}"));
            fs::create_dir(&path).unwrap();
            path
        })
        .collect();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let config = OffloadConfig {
        job_id: "synthetic-card".into(),
        source_path: source.clone(),
        dest_paths: destinations.clone(),
        app_data_dir: app_data,
        buffer_size: 64 * 1024,
        cascade: destination_count > 1,
        ..Default::default()
    };
    let result = OffloadWorkflow::new(config, db.clone(), tx)
        .execute()
        .await
        .unwrap();
    assert!(result.success, "{:?}", result.errors);
    assert_eq!(
        (result.total_files, result.total_bytes),
        (file_count, total_bytes)
    );
    assert_eq!(result.failed_files, 0);
    assert_eq!(result.mhl_paths.len(), destinations.len());
    let mut completed = false;
    while let Ok(event) = rx.try_recv() {
        match event {
            OffloadEvent::Error { message } => panic!("{message}"),
            OffloadEvent::Complete {
                total_files,
                failed_files,
                ..
            } => {
                assert_eq!((total_files, failed_files), (file_count, 0));
                completed = true;
            }
            _ => {}
        }
    }
    assert!(completed, "missing completion event");

    for destination in &destinations {
        for (relative, expected_hash) in &files {
            let bytes = fs::read(destination.join(relative)).unwrap();
            assert_eq!(
                Sha256::digest(bytes),
                *expected_hash,
                "mismatch in {relative}"
            );
        }
        let report = verify_mhl_path(destination, MhlVerifyOptions::default()).unwrap();
        assert!(report.summary.success, "{:?}", report.issues);
        assert_eq!(report.summary.passed, file_count);
        assert_eq!(report.summary.chain_valid, 1);
    }

    // Reopen the file-backed database to validate the persisted checkpoints.
    drop(db);
    let conn = db::init_database(db_path.to_str().unwrap()).unwrap();
    let progress = checkpoint::get_job_progress(&conn, "synthetic-card").unwrap();
    assert_eq!(progress.completed, file_count * destination_count);
    assert_eq!(
        (progress.failed, progress.pending, progress.skipped),
        (0, 0, 0)
    );
    assert!(result.mhl_paths.iter().all(|path| Path::is_file(path)));
}

#[tokio::test]
async fn synthetic_card_small_offload() {
    verify_synthetic_offload(5, 1).await;
}

#[tokio::test]
async fn synthetic_card_full_offload() {
    verify_synthetic_offload(40, 2).await;
}
