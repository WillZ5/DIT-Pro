//! Durable bindings for the NAS worker. The desktop job tables remain the copy checkpoint.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use app_lib::checkpoint::{self, TaskHashes};
use app_lib::copy_engine::atomic_writer::AtomicWriter;
use app_lib::hash_engine::{hash_file, HashAlgorithm, HashEngineConfig};
use app_lib::mhl::{
    self,
    verifier::{verify_mhl_path, MhlVerifyOptions},
};
use app_lib::workflow::OffloadConfig;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::nas_progress::{self, Inventory};

pub struct Source {
    pub files: BTreeMap<PathBuf, u64>,
    fingerprint: String,
}

impl Source {
    pub fn unchanged(&self, other: &Source) -> bool {
        self.fingerprint == other.fingerprint
    }
}

#[cfg(unix)]
fn identity(md: &Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("{}:{}", md.dev(), md.ino())
}

#[cfg(windows)]
fn identity(md: &Metadata) -> String {
    // NAS deployments use Unix device/inode identities. On Windows, NTFS creation
    // times supply the directory stamp without depending on Rust debug formatting.
    use std::os::windows::fs::MetadataExt;
    md.creation_time().to_string()
}

pub fn inspect_source(source: &Path, output: &Path, state: &Path) -> Result<Source> {
    let output = identity(&fs::metadata(output)?);
    let state = identity(&fs::metadata(state)?);
    let ignored = mhl::DEFAULT_IGNORE_PATTERNS
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>();
    let mut seen = HashSet::new();
    let mut stack = vec![(source.to_path_buf(), false)];
    let mut files = BTreeMap::new();
    let mut stamps = BTreeMap::new();
    while let Some((dir, ignored_parent)) = stack.pop() {
        let id = identity(&fs::metadata(&dir)?);
        ensure!(
            id != output && id != state,
            "Output or database directory overlaps the source"
        );
        ensure!(
            seen.insert(id),
            "Repeated source directory: {}",
            dir.display()
        );
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            ensure!(
                kind.is_dir() || kind.is_file(),
                "Link or special source entry: {}",
                path.display()
            );
            let rel = path.strip_prefix(source)?;
            let name = rel
                .to_str()
                .context("Source filename is not UTF-8")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            let skip_media = ignored_parent || mhl::should_ignore(&name, &ignored);
            if kind.is_dir() {
                // Visit ignored folders too to detect nested writable bind mounts.
                stack.push((path, skip_media));
            } else if !skip_media {
                let md = entry.metadata()?;
                files.insert(rel.to_owned(), md.len());
                #[cfg(unix)]
                let stamp = {
                    use std::os::unix::fs::MetadataExt;
                    format!(
                        "{}:{}:{}:{}:{}:{}",
                        identity(&md),
                        md.len(),
                        md.mtime(),
                        md.mtime_nsec(),
                        md.ctime(),
                        md.ctime_nsec()
                    )
                };
                #[cfg(windows)]
                let stamp = {
                    use std::os::windows::fs::MetadataExt;
                    format!("{}:{}:{}", identity(&md), md.len(), md.last_write_time())
                };
                stamps.insert(name, stamp);
            }
        }
    }
    ensure!(!files.is_empty(), "No media files found in source");
    let mut digest = Sha256::new();
    digest.update(identity(&fs::metadata(source)?).as_bytes());
    digest.update(serde_json::to_vec(&stamps)?);
    Ok(Source {
        files,
        fingerprint: format!("{:x}", digest.finalize()),
    })
}

pub fn lock_state(database: &Path) -> Result<File> {
    let mut name = database.as_os_str().to_os_string();
    name.push(".nas-lock");
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let file = options.open(&name)?;
    ensure!(file.metadata()?.is_file(), "Invalid NAS lock file");
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // Close releases this process lock even after SIGKILL.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("Another worker is using the NAS database");
        }
    }
    Ok(file)
}

pub fn schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA synchronous=FULL;
         CREATE TABLE IF NOT EXISTS nas_jobs (
        job_id TEXT PRIMARY KEY, console_id TEXT UNIQUE, source TEXT NOT NULL,
        destination TEXT NOT NULL UNIQUE, fingerprint TEXT NOT NULL,
        archive_identity TEXT NOT NULL, staging TEXT
    )",
    )?;
    Ok(())
}

pub struct Binding {
    pub job_id: String,
    fingerprint: String,
    archive_identity: String,
    staging: Option<PathBuf>,
    console_id: Option<String>,
}

pub fn find(
    conn: &Connection,
    source: &Path,
    dest: &Path,
    supplied_id: Option<&str>,
) -> Result<Option<Binding>> {
    let row = conn.query_row("SELECT job_id,fingerprint,archive_identity,staging,console_id,source FROM nas_jobs WHERE destination=?",
        [dest.to_str().unwrap()], |r| Ok((Binding { job_id:r.get(0)?, fingerprint:r.get(1)?, archive_identity:r.get(2)?, staging:r.get::<_,Option<String>>(3)?.map(PathBuf::from), console_id:r.get(4)? },r.get::<_,String>(5)?))).optional()?;
    if let Some((binding, stored_source)) = row {
        ensure!(
            Path::new(&stored_source) == source,
            "Checkpoint source path differs"
        );
        if let Some(id) = supplied_id {
            ensure!(
                binding.job_id == id || binding.console_id.as_deref() == Some(id),
                "Checkpoint belongs to a different job"
            );
        }
        return Ok(Some(binding));
    }
    Ok(None)
}

pub fn legacy(
    conn: &Connection,
    source: &Path,
    dest: &Path,
    id: Option<&str>,
) -> Result<Option<String>> {
    let mut stmt = conn.prepare("SELECT id, config_json FROM jobs WHERE source_path=?")?;
    let mut candidates = Vec::new();
    for row in stmt.query_map([source.to_str().unwrap()], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })? {
        let (job, config) = row?;
        let Some(config) = config.and_then(|s| serde_json::from_str::<OffloadConfig>(&s).ok())
        else {
            continue;
        };
        if config.dest_paths.as_slice() == [dest]
            && config.source_path == source
            && config.job_id == job
        {
            candidates.push(job)
        }
    }
    ensure!(
        candidates.len() <= 1,
        "Multiple jobs match this source and destination"
    );
    if let Some(id) = id {
        let used:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?1 UNION ALL SELECT 1 FROM nas_jobs WHERE console_id=?1 OR job_id=?1)",[id],|r|r.get(0))?;
        ensure!(
            !used || candidates.first().is_some_and(|candidate| candidate == id),
            "Job ID belongs to another checkpoint"
        );
    }
    Ok(candidates.pop())
}

fn record(conn: &Connection, b: &Binding, source: &Path, dest: &Path) -> Result<()> {
    conn.execute("INSERT INTO nas_jobs(job_id,console_id,source,destination,fingerprint,archive_identity,staging) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![b.job_id,b.console_id,source.to_str(),dest.to_str(),b.fingerprint,b.archive_identity,b.staging.as_ref().and_then(|p|p.to_str())])?;
    Ok(())
}

pub fn reserve(
    conn: &Connection,
    source: &Path,
    dest: &Path,
    snapshot: &Source,
    id: Option<&str>,
) -> Result<Binding> {
    ensure!(
        !dest.try_exists()?,
        "Destination already exists: {}",
        dest.display()
    );
    let job_id = id
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    ensure!(!conn.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?1 UNION ALL SELECT 1 FROM nas_jobs WHERE console_id=?1 OR job_id=?1)",[&job_id],|r|r.get::<_,bool>(0))?, "Job ID is already in use");
    let stage = dest.with_file_name(format!(".dit-reserve-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&stage)?;
    #[cfg(unix)]
    File::open(stage.parent().unwrap())?.sync_all()?;
    let b = Binding {
        job_id,
        console_id: id.map(str::to_owned),
        fingerprint: snapshot.fingerprint.clone(),
        archive_identity: identity(&fs::metadata(&stage)?),
        staging: Some(stage.clone()),
    };
    if let Err(e) = record(conn, &b, source, dest) {
        let _ = fs::remove_dir(stage);
        return Err(e);
    }
    Ok(b)
}

pub fn bind_legacy(
    conn: &Connection,
    job_id: String,
    source: &Path,
    dest: &Path,
    snapshot: &Source,
    id: Option<&str>,
) -> Result<Binding> {
    let binding = Binding {
        job_id,
        console_id: id.map(str::to_owned),
        fingerprint: snapshot.fingerprint.clone(),
        archive_identity: identity(&fs::symlink_metadata(dest)?),
        staging: None,
    };
    record(conn, &binding, source, dest)?;
    Ok(binding)
}

pub fn publish(conn: &Connection, b: &Binding, dest: &Path, snapshot: &Source) -> Result<()> {
    ensure!(
        snapshot.fingerprint == b.fingerprint,
        "Source identity or file inventory changed since the original offload"
    );
    if fs::symlink_metadata(dest).is_err() {
        let stage = b.staging.as_ref().context("Bound archive is missing")?;
        ensure!(
            stage.parent() == dest.parent()
                && stage
                    .file_name()
                    .is_some_and(|x| x.to_string_lossy().starts_with(".dit-reserve-")),
            "Invalid reservation"
        );
        let md = fs::symlink_metadata(stage).context("Missing original archive reservation")?;
        ensure!(
            md.is_dir()
                && identity(&md) == b.archive_identity
                && fs::read_dir(stage)?.next().is_none(),
            "Archive reservation changed"
        );
        publish_exclusive(stage, dest)?;
    }
    let md = fs::symlink_metadata(dest)?;
    ensure!(
        md.is_dir() && identity(&md) == b.archive_identity,
        "Archive directory was replaced"
    );
    if b.staging.is_some() {
        #[cfg(unix)]
        File::open(dest.parent().unwrap())?.sync_all()?;
        conn.execute(
            "UPDATE nas_jobs SET staging=NULL WHERE job_id=?",
            [&b.job_id],
        )?;
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish_exclusive(from: &Path, to: &Path) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .context("Cannot publish new archive directory");
    }
    Ok(())
}

#[cfg(windows)]
fn publish_exclusive(from: &Path, to: &Path) -> Result<()> {
    Ok(fs::rename(from, to)?)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn publish_exclusive(_from: &Path, _to: &Path) -> Result<()> {
    anyhow::bail!("Exclusive directory publication is unsupported on this platform")
}

pub fn validate_archive(dest: &Path, source: &Source) -> Result<()> {
    let mut allowed = HashSet::new();
    for rel in source.files.keys() {
        allowed.insert(rel.clone());
        allowed.insert(AtomicWriter::temp_path_for(rel));
        allowed.extend(rel.ancestors().skip(1).map(Path::to_owned));
    }
    let mut stack = vec![dest.to_owned()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let rel = path.strip_prefix(dest)?;
            let md = fs::symlink_metadata(&path)?;
            ensure!(
                md.is_dir() || md.is_file(),
                "Archive contains a link or special file: {}",
                rel.display()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(
                    !md.is_file() || md.nlink() == 1,
                    "Archive contains a hard-linked file: {}",
                    rel.display()
                );
            }
            ensure!(
                allowed.contains(rel) || rel.starts_with(mhl::ASCMHL_DIR_NAME),
                "Unexpected archive entry: {}",
                rel.display()
            );
            if md.is_dir() {
                ensure!(
                    !source.files.contains_key(rel),
                    "Expected a regular media file: {}",
                    rel.display()
                );
                stack.push(path);
            }
        }
    }
    Ok(())
}

/// Only the first NAS generation may be retried in its dedicated archive.
fn inspect_seal_directory(dir: &Path, archive: &Path) -> Result<(Option<PathBuf>, Vec<PathBuf>)> {
    if !dir.try_exists()? {
        return Ok((None, Vec::new()));
    }
    let prefix = format!("0001_{}_", archive.file_name().unwrap().to_string_lossy());
    let mut manifest = None;
    let mut temporary = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().context("Invalid seal filename")?;
        let manifest_name = name.strip_suffix(".tmp").unwrap_or(name);
        ensure!(
            entry.file_type()?.is_file()
                && (manifest_name == mhl::CHAIN_FILE_NAME
                    || (manifest_name.starts_with(&prefix) && manifest_name.ends_with(".mhl"))),
            "Unrecognized file in NAS seal directory: {name}"
        );
        if name.ends_with(".tmp") {
            temporary.push(entry.path());
        } else if name != mhl::CHAIN_FILE_NAME {
            ensure!(
                manifest.replace(entry.path()).is_none(),
                "Multiple unbound manifests in archive"
            );
        }
    }
    Ok((manifest, temporary))
}

pub struct Recovery {
    pub inventory: Inventory,
    pub sealed: Option<PathBuf>,
    states: Vec<(String, Option<TaskHashes>)>,
    temporary: Vec<PathBuf>,
    restore_chain: Option<(PathBuf, mhl::MhlChainEntry)>,
}

pub async fn inspect(
    conn: &Connection,
    cfg: &OffloadConfig,
    snapshot: &Source,
    legacy: bool,
) -> Result<Recovery> {
    let dest = &cfg.dest_paths[0];
    let seal_dir = dest.join(mhl::ASCMHL_DIR_NAME);
    let chain = seal_dir.join(mhl::CHAIN_FILE_NAME);
    let (orphan, mut temporary) = inspect_seal_directory(&seal_dir, dest)?;
    let needs_manifest_digest = chain.exists() || orphan.is_some();
    let created: i64 = conn.query_row(
        "SELECT CAST(strftime('%s',created_at) AS INTEGER) FROM jobs WHERE id=?",
        [&cfg.job_id],
        |r| r.get(0),
    )?;
    let tasks = checkpoint::get_all_tasks(conn, &cfg.job_id)?;
    ensure!(
        tasks.len() == snapshot.files.len(),
        "Checkpoint file inventory differs from source"
    );
    let mut seen = HashSet::new();
    let mut states = Vec::new();
    let mut expected = HashMap::new();
    let mut matched_legacy = false;
    let mut inventory = Inventory {
        total_files: tasks.len(),
        total_bytes: snapshot.files.values().sum(),
        completed_files: 0,
        completed_bytes: 0,
    };
    let mut last = None;
    let hash_config = HashEngineConfig {
        algorithms: cfg.hash_algorithms.clone(),
        buffer_size: cfg.buffer_size,
    };
    for task in tasks {
        let path = Path::new(&task.source_path);
        let rel = path.strip_prefix(&cfg.source_path)?;
        let size = *snapshot
            .files
            .get(rel)
            .context("Checkpoint path missing from source")?;
        ensure!(
            seen.insert(rel.to_owned())
                && task.file_size >= 0
                && task.file_size as u64 == size
                && dest.join(rel) == Path::new(&task.dest_path),
            "Checkpoint layout mismatch: {}",
            rel.display()
        );
        let name = rel
            .to_str()
            .unwrap()
            .replace(std::path::MAIN_SEPARATOR, "/");
        if last.map_or(true, |start: Instant| {
            start.elapsed() >= Duration::from_millis(250)
        }) {
            nas_progress::checking(&name, inventory)?;
            last = Some(Instant::now());
        }
        let target = dest.join(rel);
        let partial = AtomicWriter::temp_path_for(&target);
        if partial.try_exists()? {
            ensure!(
                !snapshot.files.contains_key(partial.strip_prefix(dest)?),
                "Temporary path is also original media"
            );
            temporary.push(partial);
        }
        let target_candidate = target.is_file() && target.metadata()?.len() == size;
        if legacy && task.hash_sha256.is_none() {
            let modified = fs::metadata(path)?
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            ensure!(
                modified <= created.max(0) as u64,
                "Unhashed legacy source file was modified after this job started: {}",
                rel.display()
            );
        }
        if !target_candidate
            && !needs_manifest_digest
            && task.hash_sha256.is_none()
            && task.hash_xxh64.is_none()
        {
            // The copy engine hashes these bytes during write. The persisted source snapshot
            // and final tree check guard previously untouched files against a card change.
            states.push((task.task_id, None));
            continue;
        }
        let src = hash_file(path, &hash_config).await?;
        let sha = src
            .iter()
            .find(|h| h.algorithm == HashAlgorithm::SHA256)
            .context("Missing SHA256")?
            .hex_digest
            .clone();
        let xxh = src
            .iter()
            .find(|h| h.algorithm == HashAlgorithm::XXH64)
            .context("Missing XXH64")?
            .hex_digest
            .clone();
        ensure!(
            task.hash_sha256.as_ref().map_or(true, |h| *h == sha)
                && task.hash_xxh64.as_ref().map_or(true, |h| *h == xxh),
            "Source digest differs from checkpoint: {}",
            rel.display()
        );
        let good = target_candidate
            && hash_file(&target, &hash_config).await?.iter().all(|h| {
                src.iter()
                    .any(|v| v.algorithm == h.algorithm && v.hex_digest == h.hex_digest)
            });
        if good {
            matched_legacy |= task.hash_sha256.is_some();
            inventory.completed_bytes += size;
            inventory.completed_files += 1;
        }
        if needs_manifest_digest {
            expected.insert(
                name,
                src.into_iter()
                    .map(|h| (h.algorithm, h.hex_digest))
                    .collect(),
            );
        }
        states.push((
            task.task_id,
            good.then_some(TaskHashes {
                sha256: Some(sha),
                xxh64: Some(xxh),
                ..Default::default()
            }),
        ));
    }
    ensure!(
        !legacy || matched_legacy,
        "Legacy archive cannot be identified from its saved media digests; start a new offload"
    );
    let mut restore_chain = None;
    let sealed = if chain.exists() {
        let report = verify_mhl_path(
            dest,
            MhlVerifyOptions {
                chain_only: true,
                ..Default::default()
            },
        )?;
        ensure!(
            report.summary.success && report.chain_results.len() == 1,
            "Existing archive manifest chain differs"
        );
        let manifest = PathBuf::from(&report.chain_results[0].manifest_path);
        ensure!(
            app_lib::mhl::verifier::matches_file_inventory(&manifest, &expected)?,
            "Existing manifest differs from checkpoint inventory"
        );
        Some(manifest)
    } else if let Some(manifest) = orphan {
        // Power loss after publishing the first generation but before its chain.
        ensure!(
            mhl::verifier::matches_file_inventory(&manifest, &expected)?,
            "Unpublished manifest differs from the original inventory"
        );
        let bytes = fs::read(&manifest)?;
        let entry = mhl::MhlChainEntry {
            sequence_nr: 1,
            path: manifest
                .file_name()
                .unwrap()
                .to_str()
                .context("Invalid manifest filename")?
                .to_owned(),
            reference_hash: format!("{:x}", Sha256::digest(&bytes)),
        };
        restore_chain = Some((chain, entry));
        Some(manifest)
    } else {
        None
    };
    Ok(Recovery {
        inventory,
        sealed,
        states,
        temporary,
        restore_chain,
    })
}

pub async fn apply(conn: &mut Connection, job_id: &str, recovery: &Recovery) -> Result<()> {
    if let Some((chain, entry)) = &recovery.restore_chain {
        mhl::xml_writer::write_chain_file(chain, std::slice::from_ref(entry)).await?;
    }
    for path in &recovery.temporary {
        if path.try_exists()? {
            fs::remove_file(path)?;
        }
    }
    let tx = conn.transaction()?;
    for (id, hashes) in &recovery.states {
        if let Some(hashes) = hashes {
            checkpoint::update_task_completed(&tx, id, hashes)?;
        } else {
            checkpoint::update_task_status(&tx, id, checkpoint::STATUS_PENDING)?;
        }
    }
    checkpoint::update_job_status(&tx, job_id, "verifying")?;
    tx.commit()?;
    Ok(())
}
