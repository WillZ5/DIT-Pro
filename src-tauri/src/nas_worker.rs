//! Headless DIT Pro worker. A single invocation performs one local operation.
mod nas_checkpoint;
mod nas_progress;
mod nas_readouts;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{bail, ensure, Context, Result};
use app_lib::mhl::verifier::{verify_mhl_path, MhlVerifyOptions};
use app_lib::workflow::{OffloadConfig, OffloadResult, OffloadWorkflow};
use app_lib::{checkpoint, db};
use serde_json::{json, Value};

const USAGE: &str = "dit-nas offload <source-dir> <new-destination-dir> <db-file> | dit-nas resume <source-dir> <existing-destination-dir> <db-file> | dit-nas verify <existing-destination-dir>";

/// Canonicalize the existing parent, preserving a new leaf for atomic creation.
fn resolve_child(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .context("Expected a file or directory name")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent
        .canonicalize()
        .with_context(|| format!("Invalid parent of {}", path.display()))?;
    ensure!(
        parent.is_dir(),
        "Parent is not a directory: {}",
        parent.display()
    );
    Ok(parent.join(name))
}

fn enforce_mounted_root(path: &Path, root_setting: &str, allow_root: bool) -> Result<()> {
    if let Some(root) = std::env::var_os(root_setting) {
        let root = PathBuf::from(root)
            .canonicalize()
            .context("Cannot resolve the configured NAS storage root")?;
        ensure!(
            root.is_dir() && path.starts_with(&root) && (allow_root || path != root),
            "Path is outside the configured NAS storage root"
        );
    }
    Ok(())
}

fn check_database_files(database: &Path) -> Result<()> {
    for suffix in ["", "-journal", "-wal", "-shm", ".nas-lock"] {
        let mut name = database.as_os_str().to_owned();
        name.push(suffix);
        match fs::symlink_metadata(&name) {
            Ok(metadata) => {
                ensure!(
                    metadata.is_file(),
                    "Database paths must be regular files: {:?}",
                    name
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        metadata.nlink() == 1,
                        "Database paths cannot have hard links: {:?}",
                        name
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

async fn offload(
    source: &Path,
    destination: &Path,
    database: &Path,
    resume: bool,
) -> Result<Value> {
    let start = Instant::now();
    ensure!(
        fs::symlink_metadata(source)
            .context("Cannot open source")?
            .is_dir(),
        "Source must be an existing directory, not a link"
    );
    let source = source.canonicalize()?;
    let destination = resolve_child(destination)?;
    enforce_mounted_root(&source, "DIT_NAS_SOURCE_ROOT", true)?;
    enforce_mounted_root(&destination, "DIT_NAS_ARCHIVE_ROOT", false)?;
    let database = resolve_child(database)?;
    let db_path = database.to_str().context("Database path is not UTF-8")?;
    ensure!(
        source.to_str().is_some() && destination.to_str().is_some(),
        "Media paths must be UTF-8"
    );
    ensure!(
        !destination.starts_with(&source) && !source.starts_with(&destination),
        "Source and destination overlap"
    );
    ensure!(
        !database.starts_with(&source)
            && !database.starts_with(&destination)
            && !source.starts_with(&database),
        "Database must be outside source and destination"
    );
    let supplied_id = std::env::var("DIT_NAS_JOB_ID").ok();
    let id = supplied_id.as_deref();
    ensure!(
        id.map_or(true, |s| !s.is_empty() && s.len() <= 128),
        "Invalid NAS job ID"
    );
    if !resume && fs::symlink_metadata(&destination).is_ok() {
        bail!("Destination already exists: {}", destination.display())
    }
    if resume {
        ensure!(database.is_file(), "Missing original job database")
    }
    let output_parent = destination.parent().unwrap();
    let state_parent = database.parent().unwrap();
    let snapshot = nas_checkpoint::inspect_source(&source, output_parent, state_parent)?;
    check_database_files(&database)?;
    let _lock = nas_checkpoint::lock_state(&database)?;
    let mut conn = db::init_database(db_path)?;
    nas_checkpoint::schema(&conn)?;
    let mut binding = nas_checkpoint::find(&conn, &source, &destination, id)?;
    let legacy_id = if binding.is_none() {
        nas_checkpoint::legacy(&conn, &source, &destination, id)?
    } else {
        None
    };
    if !resume && binding.is_none() {
        ensure!(
            legacy_id.is_none(),
            "A previous job already owns this destination"
        );
        binding = Some(nas_checkpoint::reserve(
            &conn,
            &source,
            &destination,
            &snapshot,
            id,
        )?);
    }
    if let Some(b) = &binding {
        nas_checkpoint::publish(&conn, b, &destination, &snapshot)?;
    }
    let job_id = binding
        .as_ref()
        .map(|b| b.job_id.clone())
        .or(legacy_id)
        .context("No matching NAS job checkpoint")?;
    ensure!(
        fs::symlink_metadata(&destination)?.is_dir(),
        "Archive must be an existing directory, not a link"
    );
    let legacy = binding.is_none();
    let exists = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?)",
        [&job_id],
        |row| row.get::<_, bool>(0),
    )?;
    let mut config = OffloadConfig {
        job_id: job_id.clone(),
        job_name: destination
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        source_path: source.clone(),
        dest_paths: vec![destination.clone()],
        ..Default::default()
    };
    nas_checkpoint::validate_archive(&destination, &snapshot)?;
    let mut inventory = None;
    let mut sealed = None;
    let mut reused_files = 0;
    if exists {
        ensure!(resume, "Existing job must be resumed explicitly");
        let stored = checkpoint::get_job_config(&conn, &job_id)?
            .context("Missing stored offload configuration")?;
        let original: OffloadConfig = serde_json::from_str(&stored)?;
        ensure!(
            serde_json::to_value(original)? == serde_json::to_value(&config)?,
            "Stored job configuration does not match a single-target NAS offload"
        );
        let recovery = nas_checkpoint::inspect(&conn, &config, &snapshot, legacy).await?;
        ensure!(
            snapshot.unchanged(&nas_checkpoint::inspect_source(
                &source,
                output_parent,
                state_parent
            )?),
            "Source changed while checking recovery"
        );
        nas_checkpoint::validate_archive(&destination, &snapshot)?;
        if legacy {
            nas_checkpoint::bind_legacy(
                &conn,
                job_id.clone(),
                &source,
                &destination,
                &snapshot,
                id,
            )?;
        }
        nas_checkpoint::apply(&mut conn, &job_id, &recovery).await?;
        inventory = Some(recovery.inventory);
        reused_files = recovery.inventory.completed_files;
        sealed = recovery.sealed;
        if let Some(path) = &sealed {
            if reused_files == recovery.inventory.total_files {
                checkpoint::update_job_status(&conn, &job_id, "completed")?;
                return Ok(
                    json!({"success":true,"jobId":job_id,"totalFiles":reused_files,"totalBytes":recovery.inventory.total_bytes,"reusedFiles":reused_files,"failedFiles":0,"manifests":[path],"durationSecs":start.elapsed().as_secs_f64()}),
                );
            }
            config.generate_mhl = false; // Preserve the validated seal when repairing media bytes.
        }
    } else {
        ensure!(
            !legacy && fs::read_dir(&destination)?.next().is_none(),
            "Preflight archive contains unrecognized files"
        );
    }
    let db = Arc::new(Mutex::new(conn));
    let (events, receiver) = tokio::sync::mpsc::unbounded_channel();
    let workflow = OffloadWorkflow::new(config, db.clone(), events);
    let mut result: OffloadResult =
        nas_progress::run(workflow, receiver, exists, inventory).await?;
    if let Some(path) = sealed {
        result.mhl_paths = vec![path];
    }
    if let Some(i) = inventory {
        result.total_files = i.total_files;
        result.total_bytes = i.total_bytes;
    }
    if result.success {
        let final_snapshot = nas_checkpoint::inspect_source(&source, output_parent, state_parent);
        if !final_snapshot.as_ref().is_ok_and(|s| snapshot.unchanged(s)) {
            result.success = false;
            result
                .errors
                .push("Source file inventory changed during transfer".into());
            let guard = db.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            checkpoint::update_job_status(&guard, &job_id, "completed_with_errors")?;
        }
    }
    let success = result.success && result.failed_files == 0 && result.mhl_paths.len() == 1;
    let mut response = json!({
        "success": success, "jobId": result.job_id, "totalFiles": result.total_files,
        "totalBytes": result.total_bytes, "failedFiles": result.failed_files,
        "manifests": result.mhl_paths, "reusedFiles": reused_files, "durationSecs": result.duration_secs,
    });
    if !success {
        response["error"] = json!(result
            .errors
            .first()
            .map(String::as_str)
            .unwrap_or("Offload or MHL sealing did not complete"));
    }
    Ok(response)
}

fn verify(destination: &Path) -> Result<Value> {
    ensure!(
        destination.is_dir(),
        "Verification needs an existing destination directory"
    );
    let destination = destination.canonicalize()?;
    enforce_mounted_root(&destination, "DIT_NAS_ARCHIVE_ROOT", false)?;
    let report = verify_mhl_path(&destination, MhlVerifyOptions::default())?;
    let summary = report.summary;
    let mut response = json!({
        "success": summary.success, "totalFiles": summary.total_files, "passed": summary.passed,
        "failed": summary.failed, "missing": summary.missing, "errors": summary.errors,
        "chainValid": summary.chain_valid, "chainInvalid": summary.chain_invalid,
        "durationSecs": summary.duration_secs,
    });
    if let Some(issue) = report.issues.first() {
        response["error"] = json!(issue.message);
    }
    Ok(response)
}

fn verify_desktop(destination: &Path, raw_options: &std::ffi::OsStr) -> Result<Value> {
    let options = raw_options
        .to_str()
        .context("Invalid MHL verification options")?;
    let options: MhlVerifyOptions = serde_json::from_str(options)?;
    let destination = destination.canonicalize()?;
    enforce_mounted_root(&destination, "DIT_NAS_ARCHIVE_ROOT", true)?;
    Ok(serde_json::to_value(verify_mhl_path(
        &destination,
        options,
    )?)?)
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [cmd] if cmd == "settings-defaults" => {
            println!("{}", json!(app_lib::config::AppSettings::default()));
            return ExitCode::SUCCESS;
        }
        [cmd, database] if cmd == "report-readout" => {
            return match nas_readouts::run(database.as_ref()) {
                Ok(result) => {
                    println!("{result}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("{error:#}");
                    ExitCode::FAILURE
                }
            };
        }
        [cmd, destination, options] if cmd == "verify-desktop" => {
            return match verify_desktop(destination.as_ref(), options.as_ref()) {
                Ok(report) => {
                    println!("{report}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    println!(
                        "{}",
                        json!({"success": false, "error": format!("{error:#}")})
                    );
                    ExitCode::FAILURE
                }
            };
        }
        _ => {}
    }
    let result = match args.as_slice() {
        [cmd, source, dest, db] if cmd == "offload" || cmd == "resume" => {
            offload(source.as_ref(), dest.as_ref(), db.as_ref(), cmd == "resume").await
        }
        [cmd, dest] if cmd == "verify" => verify(dest.as_ref()),
        _ => {
            println!("{}", json!({ "success": false, "error": USAGE }));
            return ExitCode::from(2);
        }
    };
    let response =
        result.unwrap_or_else(|e| json!({ "success": false, "error": format!("{e:#}") }));
    println!("{response}");
    if response["success"] == true {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
