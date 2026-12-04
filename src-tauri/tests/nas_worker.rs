#![cfg(feature = "nas")]

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(command: &str, paths: &[&Path], code: i32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_dit-nas"))
        .arg(command)
        .args(paths)
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(code), "{result}");
    assert_eq!(result["success"], code == 0, "{result}");
    result
}

#[test]
fn copies_seals_and_verifies_a_real_card_then_detects_changed_media() {
    let temp = tempfile::tempdir().unwrap();
    let card = temp.path().join("Card A");
    let archive = temp.path().join("Day 01");
    let database = temp.path().join("jobs.sqlite");
    let clip = Path::new("Clips").join("镜头 01.raw");
    fs::create_dir_all(card.join("Clips")).unwrap();
    fs::write(card.join(&clip), b"sample footage").unwrap();

    let result = run("offload", &[&card, &archive, &database], 0);
    assert_eq!(result["totalFiles"], 1);
    assert_eq!(result["totalBytes"], 14);
    assert!(archive.join("ascmhl/ascmhl_chain.xml").is_file());
    assert!(database.is_file());
    let verified = run("verify", &[&archive], 0);
    assert_eq!(verified["passed"], 1);
    assert_eq!(verified["chainValid"], 1);

    fs::write(archive.join(&clip), b"altered footage").unwrap();
    assert_eq!(run("verify", &[&archive], 1)["failed"], 1);
    run("offload", &[&card, &archive, &database], 1);
    assert_eq!(fs::read(archive.join(&clip)).unwrap(), b"altered footage");
    assert_eq!(fs::read(card.join(&clip)).unwrap(), b"sample footage");
    assert_eq!(fs::read_dir(&card).unwrap().count(), 1);
}

#[test]
fn rejects_overlapping_inputs_without_creating_outputs() {
    let temp = tempfile::tempdir().unwrap();
    let card = temp.path().join("source");
    fs::create_dir(&card).unwrap();
    let archive = temp.path().join("archive");
    let db = temp.path().join("jobs.sqlite");
    run("offload", &[&card, &card.join("dest"), &db], 1);
    run("offload", &[&card, &archive, &card.join("db")], 1);
    run("offload", &[&card, &archive, &archive], 1);
    assert!(!archive.exists() && !db.exists());
    assert_eq!(fs::read_dir(&card).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn rejects_paths_outside_configured_roots_after_canonicalizing() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let sources = temp.path().join("sources");
    let archives = temp.path().join("archives");
    let outside = temp.path().join("outside");
    let card = sources.join("card");
    fs::create_dir_all(&card).unwrap();
    fs::create_dir(&archives).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(card.join("clip.bin"), b"media").unwrap();
    symlink(&outside, archives.join("aliased-parent")).unwrap();
    let database = temp.path().join("jobs.sqlite");

    for (action, paths) in [
        (
            "offload",
            vec![&card, &archives.join("aliased-parent/new"), &database],
        ),
        ("offload", vec![&outside, &archives.join("new"), &database]),
        ("verify", vec![&archives.join("aliased-parent")]),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_dit-nas"))
            .env("DIT_NAS_SOURCE_ROOT", &sources)
            .env("DIT_NAS_ARCHIVE_ROOT", &archives)
            .arg(action)
            .args(paths)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            result["error"].as_str().unwrap().contains("storage root"),
            "{result}"
        );
    }
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    assert!(!database.exists());
}

#[cfg(unix)]
#[test]
fn preserves_native_filenames_and_rejects_non_regular_archive_entries() {
    let temp = tempfile::tempdir().unwrap();
    let card = temp.path().join("card");
    let archive = temp.path().join("archive");
    fs::create_dir(&card).unwrap();
    let name = "take\\slate.raw";
    fs::write(card.join(name), b"frame").unwrap();
    run(
        "offload",
        &[&card, &archive, &temp.path().join("jobs.db")],
        0,
    );
    assert_eq!(fs::read(archive.join(name)).unwrap(), b"frame");
    run("verify", &[&archive], 0);
    fs::remove_file(archive.join(name)).unwrap();
    fs::create_dir(archive.join(name)).unwrap();
    assert_eq!(run("verify", &[&archive], 1)["errors"], 1);
}

#[cfg(unix)]
#[test]
fn refuses_links_and_special_source_entries_before_writing() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let card = temp.path().join("card");
    fs::create_dir(&card).unwrap();
    let archive = temp.path().join("archive");
    let db = temp.path().join("jobs.sqlite");

    let media = card.join("audio.bin");
    fs::write(&media, b"source bytes").unwrap();
    symlink(&media, card.join("linked")).unwrap();
    run("offload", &[&card, &archive, &db], 1);
    fs::remove_file(card.join("linked")).unwrap();

    let pipe = card.join("pipe");
    assert!(Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    run("offload", &[&card, &archive, &db], 1);
    fs::remove_file(pipe).unwrap();

    fs::hard_link(&media, &db).unwrap();
    run("offload", &[&card, &archive, &db], 1);
    assert_eq!(fs::read(&media).unwrap(), b"source bytes");
    assert!(!archive.exists());
}

fn assigned(command: &str, card: &Path, dest: &Path, db: &Path, id: &str, success: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_dit-nas"))
        .env("DIT_NAS_JOB_ID", id)
        .arg(command)
        .args([card, dest, db])
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.success(), success, "{data}");
    data
}

#[test]
fn resumes_same_job_preserves_verified_media_and_repairs_only_incomplete_files() {
    let dir = tempfile::tempdir().unwrap();
    let card = dir.path().join("card");
    let dest = dir.path().join("archive");
    let db = dir.path().join("jobs.sqlite");
    fs::create_dir(&card).unwrap();
    fs::write(card.join("one.raw"), b"first").unwrap();
    fs::write(card.join("two.raw"), b"second").unwrap();
    let id = "original-console-job";
    assigned("offload", &card, &dest, &db, id, true);
    let first = fs::metadata(dest.join("one.raw"))
        .unwrap()
        .modified()
        .unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    assert_eq!(
        conn.query_row("SELECT id FROM jobs", [], |r| r.get::<_, String>(0))
            .unwrap(),
        id
    );
    fs::remove_dir_all(dest.join("ascmhl")).unwrap();
    fs::remove_file(dest.join("two.raw")).unwrap();
    fs::write(dest.join("two.raw.tmp"), b"par").unwrap();
    conn.execute("UPDATE copy_tasks SET status='copying',hash_sha256=NULL,hash_xxh64=NULL WHERE dest_path LIKE '%two.raw'",[]).unwrap();
    let resumed = assigned("resume", &card, &dest, &db, id, true);
    assert_eq!(resumed["jobId"], id);
    assert_eq!(resumed["reusedFiles"], 1);
    assert_eq!(resumed["totalFiles"], 2);
    assert_eq!(
        first,
        fs::metadata(dest.join("one.raw"))
            .unwrap()
            .modified()
            .unwrap()
    );
    assert!(!dest.join("two.raw.tmp").exists());
    let chain = fs::read(dest.join("ascmhl/ascmhl_chain.xml")).unwrap();
    assert_eq!(
        assigned("resume", &card, &dest, &db, id, true)["reusedFiles"],
        2
    );
    fs::write(dest.join("two.raw"), b"tamper").unwrap();
    assert_eq!(
        assigned("resume", &card, &dest, &db, id, true)["reusedFiles"],
        1
    );
    assert_eq!(
        fs::read(dest.join("ascmhl/ascmhl_chain.xml")).unwrap(),
        chain
    );
    assert_eq!(run("verify", &[&dest], 0)["passed"], 2);
    assert_eq!(
        conn.query_row("SELECT count(*) FROM jobs", [], |r| r.get::<_, usize>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM copy_tasks", [], |r| r
            .get::<_, usize>(0))
            .unwrap(),
        2
    );
    assigned("resume", &card, &dest, &db, "wrong-id", false);
    fs::write(card.join("two.raw"), b"swap!!").unwrap();
    assigned("resume", &card, &dest, &db, id, false);
    assert_eq!(fs::read(dest.join("two.raw")).unwrap(), b"second");
}

#[test]
fn recognizes_unambiguous_beta1_job_and_rejects_unbound_archive() {
    let dir = tempfile::tempdir().unwrap();
    let card = dir.path().join("card");
    let dest = dir.path().join("archive");
    let db = dir.path().join("jobs.db");
    fs::create_dir(&card).unwrap();
    fs::write(card.join("clip"), b"media").unwrap();
    let original = run("offload", &[&card, &dest, &db], 0);
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("DROP TABLE nas_jobs").unwrap();
    let recovered = assigned("resume", &card, &dest, &db, "legacy-console-id", true);
    assert_eq!(original["jobId"], recovered["jobId"]);
    assert_eq!(recovered["reusedFiles"], 1);
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    assigned("resume", &card, &elsewhere, &db, "legacy-console-id", false);
    fs::rename(&dest, dir.path().join("original-archive")).unwrap();
    fs::create_dir(&dest).unwrap();
    assigned("resume", &card, &dest, &db, "legacy-console-id", false);
    assert_eq!(fs::read_dir(dest).unwrap().count(), 0);
}

#[test]
fn retries_reserved_directory_before_checkpoint_creation() {
    let tmp = tempfile::tempdir().unwrap();
    let card = tmp.path().join("card");
    let archive = tmp.path().join("archive");
    let db = tmp.path().join("jobs.db");
    fs::create_dir(&card).unwrap();
    fs::write(card.join("clip"), b"footage").unwrap();
    let id = "preflight-job";
    assigned("offload", &card, &archive, &db, id, true);
    // Reconstruct the durable boundary immediately before the exclusive directory rename.
    fs::remove_dir_all(archive.join("ascmhl")).unwrap();
    fs::remove_file(archive.join("clip")).unwrap();
    let stage = archive.with_file_name(".dit-reserve-test");
    fs::rename(&archive, &stage).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("DELETE FROM copy_tasks; DELETE FROM jobs;")
        .unwrap();
    conn.execute(
        "UPDATE nas_jobs SET staging=? WHERE job_id=?",
        rusqlite::params![stage.canonicalize().unwrap().to_str(), id],
    )
    .unwrap();
    let output = assigned("offload", &card, &archive, &db, id, true);
    assert_eq!(output["jobId"], id);
    assert!(!stage.exists());
    assert_eq!(run("verify", &[&archive], 0)["passed"], 1);
}

#[test]
fn resumes_between_manifest_and_chain_publication_without_creating_another_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let card = tmp.path().join("card");
    let archive = tmp.path().join("archive");
    let db = tmp.path().join("jobs.db");
    fs::create_dir(&card).unwrap();
    fs::write(card.join("clip"), b"footage").unwrap();
    let id = "seal-job";
    let initial = assigned("offload", &card, &archive, &db, id, true);
    let mhl = archive.join("ascmhl");
    let chain_path = mhl.join("ascmhl_chain.xml");
    let chain = fs::read(&chain_path).unwrap();
    fs::remove_file(&chain_path).unwrap();
    fs::write(mhl.join("ascmhl_chain.xml.tmp"), b"<").unwrap();
    fs::write(archive.join("clip.tmp"), b"old partial").unwrap();
    let result = assigned("resume", &card, &archive, &db, id, true);
    assert_eq!(result["reusedFiles"], 1);
    assert_eq!(result["manifests"], initial["manifests"]);
    assert_eq!(fs::read(&chain_path).unwrap(), chain);
    assert_eq!(fs::read_dir(mhl).unwrap().count(), 2);
    assert!(!archive.join("clip.tmp").exists());
    assert_eq!(run("verify", &[&archive], 0)["passed"], 1);
}

#[cfg(unix)]
#[test]
fn resume_refuses_archive_link_or_foreign_media_without_touching_source() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let card = tmp.path().join("card");
    let archive = tmp.path().join("archive");
    let db = tmp.path().join("jobs.db");
    fs::create_dir(&card).unwrap();
    fs::write(card.join("clip"), b"footage").unwrap();
    let id = "bound-job";
    assigned("offload", &card, &archive, &db, id, true);
    fs::write(archive.join("other.media"), b"foreign").unwrap();
    assigned("resume", &card, &archive, &db, id, false);
    fs::remove_file(archive.join("other.media")).unwrap();
    symlink(card.join("clip"), archive.join("clip.tmp")).unwrap();
    assigned("resume", &card, &archive, &db, id, false);
    assert_eq!(fs::read(card.join("clip")).unwrap(), b"footage");
}
