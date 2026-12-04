//! Offload Workflow — End-to-end card offload pipeline orchestrator.
//!
//! Coordinates all modules into a complete offload process:
//!
//! ```text
//! ┌─────────┐    ┌──────────────┐    ┌────────┐    ┌────────┐    ┌──────┐
//! │PreFlight│ →  │SourceVerify  │ →  │  Copy  │ →  │Verify  │ →  │ Seal │
//! │(space,  │    │(hash source  │    │(read 1 │    │(re-read│    │(MHL  │
//! │ devices)│    │ files first) │    │write N)│    │ check) │    │gen)  │
//! └─────────┘    └──────────────┘    └────────┘    └────────┘    └──────┘
//! ```
//!
//! ## Features
//! - **Read-once-write-many**: Source read once, written to all destinations simultaneously
//! - **Inline verification**: Hashes computed during copy, no second read for basic check
//! - **Post-copy verification**: Optional re-read of destinations for paranoid verification
//! - **Crash recovery**: SQLite checkpoint ensures safe resume after any interruption
//! - **ASC MHL sealing**: Chain-of-custody manifests generated after successful copy
//! - **Event-driven progress**: Real-time events for frontend display

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::checkpoint::{self, TaskHashes, STATUS_COPYING};
use crate::copy_engine::{self, CopyEngineConfig};
use crate::hash_engine::{self, HashAlgorithm, HashEngineConfig, HashResult};
use crate::mhl::{self, MhlConfig, MhlProcessType};
use crate::volume;

// ─── Configuration ───────────────────────────────────────────────────────

const PROGRESS_EMIT_INTERVAL: Duration = if cfg!(feature = "nas") {
    Duration::from_millis(250)
} else {
    Duration::from_secs(2)
};

/// User's decision for a conflicting file
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictAction {
    Skip,
    Overwrite,
    KeepBoth,
}

/// A single conflict resolution from the user
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictResolution {
    pub rel_path: String,
    pub dest_path: String,
    pub action: ConflictAction,
}

/// Configuration for an offload workflow
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OffloadConfig {
    pub job_id: String,
    pub job_name: String,
    pub source_path: PathBuf,
    pub dest_paths: Vec<PathBuf>,
    pub hash_algorithms: Vec<HashAlgorithm>,
    pub buffer_size: usize,
    /// Hash source files before copy to establish baseline
    pub source_verify: bool,
    /// Re-read destination files after copy and compare hashes
    pub post_verify: bool,
    /// Generate ASC MHL manifests after successful copy
    pub generate_mhl: bool,
    pub max_retries: u32,
    /// Cascading copy: copy to first (fastest) dest first, then cascade from
    /// that copy to remaining (slower) destinations. Frees source card sooner.
    #[serde(default)]
    pub cascade: bool,
    /// Optional per-file conflict resolutions from duplicate detection dialog.
    /// Key: "rel_path::dest_path" → action
    #[serde(default)]
    pub conflict_resolutions: HashMap<String, ConflictAction>,
    /// Application data directory (for thumbnails and DB)
    #[serde(default)]
    pub app_data_dir: PathBuf,
    /// Whether to generate proxy files after offload
    #[serde(default)]
    pub generate_proxies: bool,
    /// Configuration for proxy generation
    #[serde(default)]
    pub proxy_config: crate::camera::transcode::ProxyConfig,
    /// Configuration for cloud synchronization
    #[serde(default)]
    pub cloud_config: crate::cloud_sync::CloudConfig,
}

impl Default for OffloadConfig {
    fn default() -> Self {
        Self {
            job_id: uuid::Uuid::new_v4().to_string(),
            job_name: "Offload".to_string(),
            source_path: PathBuf::new(),
            dest_paths: Vec::new(),
            hash_algorithms: vec![HashAlgorithm::XXH64, HashAlgorithm::SHA256],
            buffer_size: 4 * 1024 * 1024,
            source_verify: true,
            post_verify: true,
            generate_mhl: true,
            max_retries: 3,
            cascade: false,
            conflict_resolutions: HashMap::new(),
            app_data_dir: PathBuf::new(),
            generate_proxies: false,
            proxy_config: crate::camera::transcode::ProxyConfig::default(),
            cloud_config: crate::cloud_sync::CloudConfig::default(),
        }
    }
}

// ─── Phase & Event Types ─────────────────────────────────────────────────

/// Current phase of the offload workflow
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OffloadPhase {
    PreFlight,
    SourceVerify,
    Copying,
    /// Cascading: copying from primary (fast) dest → secondary (slower) dests
    Cascading,
    Verifying,
    Transcoding,
    CloudSync,
    Sealing,
    Complete,
    Failed,
    Terminated,
}

impl std::fmt::Display for OffloadPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PreFlight => write!(f, "Pre-Flight Check"),
            Self::SourceVerify => write!(f, "Source Verification"),
            Self::Copying => write!(f, "Copying"),
            Self::Cascading => write!(f, "Cascading to Secondary Destinations"),
            Self::Verifying => write!(f, "Post-Copy Verification"),
            Self::Transcoding => write!(f, "Transcoding Proxies"),
            Self::CloudSync => write!(f, "Syncing to Cloud"),
            Self::Sealing => write!(f, "MHL Sealing"),
            Self::Complete => write!(f, "Complete"),
            Self::Failed => write!(f, "Failed"),
            Self::Terminated => write!(f, "Terminated"),
        }
    }
}

/// Events emitted during the offload workflow for frontend updates
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum OffloadEvent {
    PhaseChanged {
        phase: OffloadPhase,
        message: String,
        /// Job name — only set on the first PhaseChanged event so the frontend
        /// can populate the name even if the event arrives before start_offload returns.
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    SourceHashCompleted {
        rel_path: String,
        hashes: Vec<HashResult>,
        file_index: usize,
        total_files: usize,
    },
    FileCopyStarted {
        rel_path: String,
        file_size: u64,
        dest_count: usize,
    },
    FileCopyCompleted {
        rel_path: String,
        file_size: u64,
        hashes: Vec<HashResult>,
        file_index: usize,
        total_files: usize,
    },
    FileVerified {
        rel_path: String,
        dest_path: String,
        verified: bool,
        mismatch_detail: Option<String>,
    },
    ProxyTranscodeStarted {
        rel_path: String,
        file_index: usize,
        total_files: usize,
    },
    ProxyTranscodeCompleted {
        rel_path: String,
        proxy_path: String,
        file_index: usize,
        total_files: usize,
    },
    JobProgress {
        completed_files: usize,
        total_files: usize,
        completed_bytes: u64,
        total_bytes: u64,
        phase: OffloadPhase,
        elapsed_secs: f64,
        /// Optional per-file status message (e.g. "Copying (3/142) file.mxf → A001")
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Warning {
        message: String,
    },
    Complete {
        total_files: usize,
        total_bytes: u64,
        duration_secs: f64,
        mhl_paths: Vec<String>,
        /// Number of files that failed during copy or verification
        #[serde(default)]
        failed_files: usize,
    },
    Error {
        message: String,
    },
    FileSkipped {
        rel_path: String,
        reason: String,
    },
    DuplicateConflict {
        rel_path: String,
        source_hash: String,
        dest_hash: String,
    },
    Paused,
    Resumed,
    Terminated,
    /// Source card/disk is no longer needed (cascade: primary copy done)
    SourceReleased {
        source_path: String,
    },
}

// ─── Result ──────────────────────────────────────────────────────────────

/// Final result of the offload workflow
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OffloadResult {
    pub job_id: String,
    pub success: bool,
    pub total_files: usize,
    pub total_bytes: u64,
    pub failed_files: usize,
    pub duration_secs: f64,
    pub source_hashes: HashMap<String, Vec<HashResult>>,
    pub mhl_paths: Vec<PathBuf>,
    pub errors: Vec<String>,
}

// ─── Source File Info ─────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct SourceFile {
    rel_path: String,
    abs_path: PathBuf,
    size: u64,
    snapshot: Option<FileSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSnapshot {
    size: u64,
    modified: Option<SystemTime>,
}

impl FileSnapshot {
    fn read(path: &Path) -> Result<Self> {
        let metadata =
            std::fs::metadata(path).with_context(|| format!("Cannot stat file: {:?}", path))?;
        if !metadata.is_file() {
            bail!("Expected regular file: {:?}", path);
        }
        Ok(Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    fn mismatch_detail(&self, current: &Self) -> Option<String> {
        if self.size != current.size {
            return Some(format!(
                "size changed from {} to {}",
                self.size, current.size
            ));
        }
        match (self.modified, current.modified) {
            (Some(expected), Some(actual)) if expected != actual => {
                Some("modification time changed".to_string())
            }
            _ => None,
        }
    }
}

// ─── Helpers ────────────────────────────────────────────────────────────

/// Extract all hash values from a Vec<HashResult> into a TaskHashes struct
fn extract_task_hashes(hash_results: &[crate::hash_engine::HashResult]) -> TaskHashes {
    use crate::hash_engine::HashAlgorithm;
    TaskHashes {
        xxh64: hash_results
            .iter()
            .find(|h| h.algorithm == HashAlgorithm::XXH64)
            .map(|h| h.hex_digest.clone()),
        sha256: hash_results
            .iter()
            .find(|h| h.algorithm == HashAlgorithm::SHA256)
            .map(|h| h.hex_digest.clone()),
        md5: hash_results
            .iter()
            .find(|h| h.algorithm == HashAlgorithm::MD5)
            .map(|h| h.hex_digest.clone()),
        xxh128: hash_results
            .iter()
            .find(|h| h.algorithm == HashAlgorithm::XXH128)
            .map(|h| h.hex_digest.clone()),
        xxh3: hash_results
            .iter()
            .find(|h| h.algorithm == HashAlgorithm::XXH3)
            .map(|h| h.hex_digest.clone()),
    }
}

/// Generate a "keep both" path by appending _copy (or _copy_2, _copy_3, etc.)
/// Example: photo.mov → photo_copy.mov → photo_copy_2.mov
fn generate_keep_both_path(dest: &Path) -> PathBuf {
    let stem = dest
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let ext = dest
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let parent = dest.parent().unwrap_or(Path::new(""));

    // Try _copy first, then _copy_2, _copy_3, etc.
    let candidate = parent.join(format!("{}_copy{}", stem, ext));
    if !candidate.exists() {
        return candidate;
    }

    for n in 2..=999 {
        let candidate = parent.join(format!("{}_copy_{}{}", stem, n, ext));
        if !candidate.exists() {
            return candidate;
        }
    }

    // Fallback: use timestamp
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    parent.join(format!("{}_{}{}", stem, ts, ext))
}

// ─── Workflow Orchestrator ───────────────────────────────────────────────

/// Cancellation token for stopping a running workflow.
/// Clone this and call `cancel()` to request cancellation.
#[derive(Clone)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// Request cancellation of the workflow.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Check if cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Get a reference to the inner AtomicBool (for passing to copy_engine).
    pub fn as_atomic(&self) -> &AtomicBool {
        &self.0
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

/// Pause token for suspending/resuming a running workflow.
/// Clone this and call `pause()` / `resume()` to control suspension.
pub struct PauseToken(Arc<AtomicBool>);

impl PauseToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }
    pub fn pause(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn resume(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
    pub fn is_paused(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    pub fn clone_token(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    /// Get a reference to the inner AtomicBool (for passing to copy_engine).
    pub fn as_atomic(&self) -> &AtomicBool {
        &self.0
    }
}

impl Default for PauseToken {
    fn default() -> Self {
        Self::new()
    }
}

/// The offload workflow orchestrator.
///
/// Ties together: space check → source hash → copy → verify → MHL seal
pub struct OffloadWorkflow {
    config: OffloadConfig,
    db: Arc<std::sync::Mutex<Connection>>,
    event_tx: mpsc::UnboundedSender<OffloadEvent>,
    cancel: CancelToken,
    pause: PauseToken,
}

impl OffloadWorkflow {
    pub fn new(
        config: OffloadConfig,
        db: Arc<std::sync::Mutex<Connection>>,
        event_tx: mpsc::UnboundedSender<OffloadEvent>,
    ) -> Self {
        Self {
            config,
            db,
            event_tx,
            cancel: CancelToken::new(),
            pause: PauseToken::new(),
        }
    }

    pub fn with_cancel(
        config: OffloadConfig,
        db: Arc<std::sync::Mutex<Connection>>,
        event_tx: mpsc::UnboundedSender<OffloadEvent>,
        cancel: CancelToken,
    ) -> Self {
        Self {
            config,
            db,
            event_tx,
            cancel,
            pause: PauseToken::new(),
        }
    }

    pub fn with_cancel_and_pause(
        config: OffloadConfig,
        db: Arc<std::sync::Mutex<Connection>>,
        event_tx: mpsc::UnboundedSender<OffloadEvent>,
        cancel: CancelToken,
        pause: PauseToken,
    ) -> Self {
        Self {
            config,
            db,
            event_tx,
            cancel,
            pause,
        }
    }

    /// Check if the workflow has been cancelled and bail if so.
    fn check_cancelled(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            bail!("Offload cancelled by user");
        }
        Ok(())
    }

    /// Wait while paused, checking for cancellation every 200ms.
    /// Emits Paused event on entry and Resumed event on exit.
    async fn check_paused(&self) -> Result<()> {
        if self.pause.is_paused() {
            self.emit(OffloadEvent::Paused);
            while self.pause.is_paused() {
                self.check_cancelled()?;
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            self.emit(OffloadEvent::Resumed);
        }
        self.check_cancelled()
    }

    /// Send an event (silently ignores if receiver dropped)
    pub fn emit(&self, event: OffloadEvent) {
        self.event_tx.send(event).ok();
    }

    /// Execute the complete offload pipeline.
    pub async fn execute(&self) -> Result<OffloadResult> {
        let start = Instant::now();
        let mut errors: Vec<String> = Vec::new();
        let mut mhl_paths: Vec<PathBuf> = Vec::new();

        // ── Phase 1: PreFlight ──────────────────────────────────────
        self.emit(OffloadEvent::PhaseChanged {
            phase: OffloadPhase::PreFlight,
            message: "Scanning source and checking destinations...".into(),
            name: Some(self.config.job_name.clone()),
        });

        let source_files = self.scan_source().await?;
        if source_files.is_empty() {
            bail!(
                "No files found in source directory: {:?}",
                self.config.source_path
            );
        }

        let total_bytes: u64 = source_files.iter().map(|f| f.size).sum();
        let total_files = source_files.len();

        // Space check is advisory — frontend already showed dialog with "Proceed Anyway" option.
        // Downgrade from hard error to warning so user's override is respected.
        if let Err(e) = self.preflight_space_check(&source_files).await {
            log::warn!("Preflight space check warning: {}", e);
            self.emit(OffloadEvent::Warning {
                message: format!("Space check: {}", e),
            });
        }
        self.create_db_records(&source_files)?;

        let mut source_tree_valid = true;
        if let Err(e) = self
            .validate_source_tree_snapshot(&source_files, "preflight")
            .await
        {
            let msg = e.to_string();
            self.emit(OffloadEvent::Warning {
                message: msg.clone(),
            });
            errors.push(msg);
            source_tree_valid = false;
        }

        // Mark job as actively copying
        {
            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
            conn.execute(
                "UPDATE jobs SET status = 'copying', updated_at = datetime('now') WHERE id = ?1",
                rusqlite::params![self.config.job_id],
            )?;
        }

        // ── Phase 2: Source Verification (optional) ─────────────────
        let mut source_hashes: HashMap<String, Vec<HashResult>> = HashMap::new();

        if self.config.source_verify && source_tree_valid {
            self.emit(OffloadEvent::PhaseChanged {
                phase: OffloadPhase::SourceVerify,
                message: format!("Hashing {} source files...", total_files),
                name: None,
            });
            source_hashes = self.hash_source_files(&source_files, &start).await?;
            if let Err(e) = self
                .validate_source_tree_snapshot(&source_files, "source verification")
                .await
            {
                let msg = e.to_string();
                self.emit(OffloadEvent::Warning {
                    message: msg.clone(),
                });
                errors.push(msg);
                source_tree_valid = false;
            }
        }

        // ── Phase 3: Copy ───────────────────────────────────────────
        let use_cascade = self.config.cascade && self.config.dest_paths.len() >= 2;

        if source_tree_valid {
            if let Err(e) = self
                .validate_source_tree_snapshot(&source_files, "copy")
                .await
            {
                let msg = e.to_string();
                self.emit(OffloadEvent::Warning {
                    message: msg.clone(),
                });
                errors.push(msg);
                source_tree_valid = false;
            }
        }

        if use_cascade && source_tree_valid {
            // Phase 3a: Source → Primary (fast) destination only
            self.emit(OffloadEvent::PhaseChanged {
                phase: OffloadPhase::Copying,
                message: format!(
                    "Copying {} files to primary destination (cascade mode)...",
                    total_files,
                ),
                name: None,
            });

            let (copy_hashes_primary, _primary_failed) = self
                .copy_to_primary(&source_files, &start, total_bytes)
                .await?;

            if !self.config.source_verify {
                source_hashes = copy_hashes_primary;
            }

            // Phase 3a-verify: Verify primary destination BEFORE releasing source.
            // This ensures data integrity — if primary copy is corrupt we can
            // retry from source before ejecting the card.
            let mut primary_verified_ok = true;
            if self.config.post_verify {
                self.emit(OffloadEvent::PhaseChanged {
                    phase: OffloadPhase::Verifying,
                    message: "Verifying primary destination...".into(),
                    name: None,
                });
                let primary_failures = self
                    .verify_single_dest(
                        &source_files,
                        &source_hashes,
                        &self.config.dest_paths[0].clone(),
                        &start,
                    )
                    .await?;

                // Auto-retry failed primary files from source (source is still available)
                if primary_failures > 0 {
                    self.emit(OffloadEvent::PhaseChanged {
                        phase: OffloadPhase::Copying,
                        message: format!(
                            "Retrying {} primary verification failure(s) from source...",
                            primary_failures
                        ),
                        name: None,
                    });
                    let retry_files = self
                        .prepare_retry_files_for_dest(&source_files, &self.config.dest_paths[0])?;
                    if !retry_files.is_empty() {
                        let retry_bytes: u64 = retry_files.iter().map(|f| f.size).sum();
                        let (retry_hashes_map, _) = self
                            .copy_to_primary(&retry_files, &start, retry_bytes)
                            .await?;
                        // Merge retry hashes
                        for (k, v) in retry_hashes_map {
                            source_hashes.insert(k, v);
                        }
                        // Re-verify retried files on primary
                        self.emit(OffloadEvent::PhaseChanged {
                            phase: OffloadPhase::Verifying,
                            message: format!(
                                "Re-verifying {} retried file(s) on primary...",
                                retry_files.len()
                            ),
                            name: None,
                        });
                        let reverify_failures = self
                            .verify_single_dest(
                                &retry_files,
                                &source_hashes,
                                &self.config.dest_paths[0].clone(),
                                &start,
                            )
                            .await?;
                        if reverify_failures > 0 {
                            primary_verified_ok = false;
                            self.emit(OffloadEvent::Warning {
                                message: format!(
                                    "{} primary file(s) still failed after retry — source card NOT released",
                                    reverify_failures
                                ),
                            });
                        }
                    }
                }
            }

            // Only release source card when primary destination is fully verified.
            // If primary still has failures, keep source card available for recovery.
            if primary_verified_ok {
                self.emit(OffloadEvent::SourceReleased {
                    source_path: self.config.source_path.to_string_lossy().to_string(),
                });
            }

            // Phase 3b: Primary → Secondary destinations (source card now free)
            self.emit(OffloadEvent::PhaseChanged {
                phase: OffloadPhase::Cascading,
                message: format!(
                    "Cascading {} files to {} secondary destination(s)...",
                    total_files,
                    self.config.dest_paths.len() - 1,
                ),
                name: None,
            });

            let _cascade_failed = self
                .cascade_from_primary(&source_files, &start, total_bytes)
                .await?;
        } else if source_tree_valid {
            // Standard: read source once → write all destinations simultaneously
            self.emit(OffloadEvent::PhaseChanged {
                phase: OffloadPhase::Copying,
                message: format!(
                    "Copying {} files to {} destination(s)...",
                    total_files,
                    self.config.dest_paths.len()
                ),
                name: None,
            });

            let (copy_hashes, _copy_failed) = self
                .copy_all_files(&source_files, &start, total_bytes, false)
                .await?;

            if !self.config.source_verify {
                source_hashes = copy_hashes;
            }
        }

        // ── Phase 4: Post-Copy Verification (optional) ──────────────
        // In cascade mode, primary dest was already verified before SourceReleased.
        // Here we only verify secondary destinations (or all dests in non-cascade mode).
        if self.config.post_verify && source_tree_valid {
            // Determine which destinations still need verification
            let dests_to_verify: Vec<PathBuf> = if use_cascade {
                // Primary already verified — only verify secondary dests
                self.config.dest_paths[1..].to_vec()
            } else {
                self.config.dest_paths.clone()
            };

            if !dests_to_verify.is_empty() {
                {
                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                    conn.execute(
                        "UPDATE jobs SET status = 'verifying', updated_at = datetime('now') WHERE id = ?1",
                        rusqlite::params![self.config.job_id],
                    )?;
                }
                let verify_label = if use_cascade {
                    "Verifying secondary destination(s)...".to_string()
                } else {
                    "Re-reading destination files for verification...".to_string()
                };
                self.emit(OffloadEvent::PhaseChanged {
                    phase: OffloadPhase::Verifying,
                    message: verify_label,
                    name: None,
                });
                let mut total_verify_failures = 0;
                for dest in &dests_to_verify {
                    let failures = self
                        .verify_single_dest(&source_files, &source_hashes, dest, &start)
                        .await?;
                    total_verify_failures += failures;
                }

                // ── Phase 4b: Auto-retry failed files ─────────────────────
                if total_verify_failures > 0 {
                    self.emit(OffloadEvent::PhaseChanged {
                        phase: OffloadPhase::Copying,
                        message: format!(
                            "Retrying {} verification failure(s)...",
                            total_verify_failures
                        ),
                        name: None,
                    });

                    let retry_files = self.prepare_retry_files(&source_files)?;
                    if !retry_files.is_empty() {
                        let retry_bytes: u64 = retry_files.iter().map(|f| f.size).sum();
                        {
                            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                            conn.execute(
                                "UPDATE jobs SET status = 'copying', updated_at = datetime('now') WHERE id = ?1",
                                rusqlite::params![self.config.job_id],
                            )?;
                        }

                        if use_cascade {
                            // Cascade mode: retry from PRIMARY dest → secondary dests
                            // (source card may already be ejected)
                            let _cascade_retry_failed = self
                                .cascade_from_primary(&retry_files, &start, retry_bytes)
                                .await?;

                            // Re-verify only secondary destinations
                            {
                                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                                conn.execute(
                                    "UPDATE jobs SET status = 'verifying', updated_at = datetime('now') WHERE id = ?1",
                                    rusqlite::params![self.config.job_id],
                                )?;
                            }
                            self.emit(OffloadEvent::PhaseChanged {
                                phase: OffloadPhase::Verifying,
                                message: format!(
                                    "Re-verifying {} retried file(s) on secondary destination(s)...",
                                    retry_files.len()
                                ),
                                name: None,
                            });

                            let mut reverify_failures = 0;
                            for dest in &dests_to_verify {
                                let failures = self
                                    .verify_single_dest(&retry_files, &source_hashes, dest, &start)
                                    .await?;
                                reverify_failures += failures;
                            }

                            self.mark_retry_successes(&retry_files)?;

                            if reverify_failures > 0 {
                                self.emit(OffloadEvent::Warning {
                                    message: format!(
                                        "{} file(s) still failed after retry verification",
                                        reverify_failures
                                    ),
                                });
                            }
                        } else {
                            // Standard mode: retry from source → all destinations
                            let (retry_hashes_map, _retry_failed) = self
                                .copy_all_files(&retry_files, &start, retry_bytes, true)
                                .await?;

                            // Merge retry hashes
                            let mut merged_hashes = source_hashes.clone();
                            for (k, v) in retry_hashes_map {
                                merged_hashes.insert(k, v);
                            }

                            // Re-verify retried files on all destinations
                            {
                                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                                conn.execute(
                                    "UPDATE jobs SET status = 'verifying', updated_at = datetime('now') WHERE id = ?1",
                                    rusqlite::params![self.config.job_id],
                                )?;
                            }
                            self.emit(OffloadEvent::PhaseChanged {
                                phase: OffloadPhase::Verifying,
                                message: format!(
                                    "Re-verifying {} retried file(s)...",
                                    retry_files.len()
                                ),
                                name: None,
                            });

                            let mut retry_errors: Vec<String> = Vec::new();
                            let reverify_failures = self
                                .verify_destinations(
                                    &retry_files,
                                    &merged_hashes,
                                    &mut retry_errors,
                                    &start,
                                )
                                .await?;
                            errors.extend(retry_errors);

                            self.mark_retry_successes(&retry_files)?;

                            if reverify_failures > 0 {
                                self.emit(OffloadEvent::Warning {
                                    message: format!(
                                        "{} file(s) still failed after retry verification",
                                        reverify_failures
                                    ),
                                });
                            }
                        }
                    }
                }
            }
        }

        // Count actual remaining failures from DB (authoritative source)
        let mut failed_count = self.count_failed_tasks()?;
        if self.config.post_verify && failed_count == 0 {
            let final_failures = self
                .run_final_destination_guard(&source_files, &source_hashes, &mut errors, &start)
                .await?;
            if final_failures > 0 {
                failed_count = self.count_failed_tasks()?;
            }
        }

        // ── Phase 5: Transcoding (optional) ─────────────────────────
        // Generate proxy files for video clips if enabled and no critical failures
        if self.config.generate_proxies && failed_count == 0 {
            self.run_transcoding(&source_files).await?;
        }

        // ── Phase 6: MHL Sealing (optional) ─────────────────────────
        if self.config.generate_mhl && failed_count == 0 {
            self.emit(OffloadEvent::PhaseChanged {
                phase: OffloadPhase::Sealing,
                message: "Generating ASC MHL manifests...".into(),
                name: None,
            });
            mhl_paths = self
                .seal_mhl(&source_files, &source_hashes, &mut errors)
                .await?;
        }

        let cleaned_sidecars = self.cleanup_appledouble_sidecars_in_destinations();
        if cleaned_sidecars > 0 {
            log::info!(
                "Cleaned {} AppleDouble sidecar file(s) from destination(s)",
                cleaned_sidecars
            );
        }

        // ── Phase 7: Cloud Synchronization (optional) ───────────────
        if self.config.cloud_config.enabled && failed_count == 0 && errors.is_empty() {
            self.run_cloud_sync(&mhl_paths).await?;
        }

        // ── Finalize ────────────────────────────────────────────────
        let duration = start.elapsed().as_secs_f64();
        let pending_count = {
            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
            let progress = checkpoint::get_job_progress(&conn, &self.config.job_id)?;
            progress.pending
        };
        let success = failed_count == 0 && errors.is_empty() && pending_count == 0;

        // Update job status
        {
            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
            let status = if success {
                "completed"
            } else {
                "completed_with_errors"
            };
            conn.execute(
                "UPDATE jobs SET status = ?1, updated_at = datetime('now') WHERE id = ?2",
                rusqlite::params![status, self.config.job_id],
            )?;
        }

        self.emit(OffloadEvent::PhaseChanged {
            phase: if success {
                OffloadPhase::Complete
            } else {
                OffloadPhase::Failed
            },
            message: if success {
                format!(
                    "Offload complete: {} files, {} in {:.1}s",
                    total_files,
                    format_bytes(total_bytes),
                    duration
                )
            } else {
                format!(
                    "Offload finished with {} error(s)",
                    errors.len() + failed_count
                )
            },
            name: None,
        });

        let result = OffloadResult {
            job_id: self.config.job_id.clone(),
            success,
            total_files,
            total_bytes,
            failed_files: failed_count,
            duration_secs: duration,
            source_hashes,
            mhl_paths,
            errors,
        };
        self.emit_completion(&result);
        Ok(result)
    }

    /// Execute a resume workflow for an existing job with pending tasks.
    /// Skips source scan, DB record creation, and source verification.
    /// Only processes pending copy tasks.
    pub async fn execute_resume(&self) -> Result<OffloadResult> {
        let start = Instant::now();
        let mut errors: Vec<String> = Vec::new();
        let mut mhl_paths: Vec<PathBuf> = Vec::new();

        // Read pending tasks from DB
        let pending_tasks = {
            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
            checkpoint::get_pending_tasks(&conn, &self.config.job_id)?
        };

        let (tasks_to_process, verify_only_resume) = if pending_tasks.is_empty() {
            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
            let job_status: String = conn
                .query_row(
                    "SELECT status FROM jobs WHERE id = ?1",
                    rusqlite::params![self.config.job_id],
                    |row| row.get(0),
                )
                .unwrap_or_default();
            let all_tasks = checkpoint::get_all_tasks(&conn, &self.config.job_id)?;
            let has_verifiable_tasks = all_tasks
                .iter()
                .any(|task| matches!(task.status.as_str(), "completed" | "skipped" | "verifying"));

            if matches!(job_status.as_str(), "verifying" | "terminated") && has_verifiable_tasks {
                (all_tasks, true)
            } else {
                bail!("No pending tasks to resume for job {}", self.config.job_id);
            }
        } else {
            (pending_tasks, false)
        };

        // Build source file list from pending tasks (deduplicate by source_path)
        let mut seen = std::collections::HashSet::new();
        let mut source_files: Vec<SourceFile> = Vec::new();
        for task in &tasks_to_process {
            if seen.insert(task.source_path.clone()) {
                let abs_path = PathBuf::from(&task.source_path);
                let rel_path = match abs_path.strip_prefix(&self.config.source_path) {
                    Ok(rel) => rel
                        .to_string_lossy()
                        .replace(std::path::MAIN_SEPARATOR, "/"),
                    Err(_) => {
                        // Path escape: abs_path is outside source_path — mark as failed
                        // to prevent writing to arbitrary locations via dest_root.join(abs_path)
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        // Fail all tasks for this source_path
                        let mut stmt = conn.prepare(
                            "SELECT id FROM copy_tasks WHERE job_id = ?1 AND source_path = ?2 AND status = 'pending'",
                        )?;
                        let task_ids: Vec<String> = stmt
                            .query_map(
                                rusqlite::params![self.config.job_id, task.source_path],
                                |row| row.get(0),
                            )?
                            .filter_map(|r| r.ok())
                            .collect();
                        for tid in &task_ids {
                            checkpoint::update_task_status(&conn, tid, checkpoint::STATUS_FAILED)?;
                        }
                        self.emit(OffloadEvent::Warning {
                            message: format!(
                                "Marking {} task(s) as failed — mismatched source path: {}",
                                task_ids.len(),
                                abs_path.display()
                            ),
                        });
                        continue;
                    }
                };
                source_files.push(SourceFile {
                    rel_path,
                    abs_path,
                    size: task.file_size as u64,
                    snapshot: FileSnapshot::read(Path::new(&task.source_path)).ok(),
                });
            }
        }

        let total_bytes: u64 = source_files.iter().map(|f| f.size).sum();
        let total_files = source_files.len();

        let copy_hashes = if verify_only_resume {
            HashMap::new()
        } else {
            // Emit resume start
            self.emit(OffloadEvent::PhaseChanged {
                phase: OffloadPhase::Copying,
                message: format!("Resuming: {} files remaining...", total_files),
                name: Some(self.config.job_name.clone()),
            });

            // Copy pending files (SkipIfVerified: hash-verifies existing files, overwrites corrupt ones)
            let (copy_hashes, _copy_failed) = self
                .copy_all_files(&source_files, &start, total_bytes, false)
                .await?;
            copy_hashes
        };

        // Post-copy verification — always run on resume (files may have been skipped
        // by SkipIfVerified; verify_destinations will compute hashes as needed)
        if self.config.post_verify {
            {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                conn.execute(
                    "UPDATE jobs SET status = 'verifying', updated_at = datetime('now') WHERE id = ?1",
                    rusqlite::params![self.config.job_id],
                )?;
            }
            self.emit(OffloadEvent::PhaseChanged {
                phase: OffloadPhase::Verifying,
                message: "Re-reading destination files for verification...".into(),
                name: None,
            });
            let mut verify_errors: Vec<String> = Vec::new();
            let verify_failures = self
                .verify_destinations(&source_files, &copy_hashes, &mut verify_errors, &start)
                .await?;

            // Auto-retry failed files
            if verify_failures > 0 {
                self.emit(OffloadEvent::PhaseChanged {
                    phase: OffloadPhase::Copying,
                    message: format!("Retrying {} verification failure(s)...", verify_failures),
                    name: None,
                });

                let retry_files = self.prepare_retry_files(&source_files)?;
                if !retry_files.is_empty() {
                    let retry_bytes: u64 = retry_files.iter().map(|f| f.size).sum();
                    {
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        conn.execute(
                            "UPDATE jobs SET status = 'copying', updated_at = datetime('now') WHERE id = ?1",
                            rusqlite::params![self.config.job_id],
                        )?;
                    }
                    let (retry_hashes_map2, _retry_failed) = self
                        .copy_all_files(&retry_files, &start, retry_bytes, true)
                        .await?;

                    // Merge retry hashes into copy_hashes for re-verification
                    let mut merged_hashes2 = copy_hashes.clone();
                    for (k, v) in retry_hashes_map2 {
                        merged_hashes2.insert(k, v);
                    }

                    // Re-verify retried files
                    {
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        conn.execute(
                            "UPDATE jobs SET status = 'verifying', updated_at = datetime('now') WHERE id = ?1",
                            rusqlite::params![self.config.job_id],
                        )?;
                    }
                    self.emit(OffloadEvent::PhaseChanged {
                        phase: OffloadPhase::Verifying,
                        message: format!("Re-verifying {} retried file(s)...", retry_files.len()),
                        name: None,
                    });

                    let mut retry_errors: Vec<String> = Vec::new();
                    let reverify_failures = self
                        .verify_destinations(
                            &retry_files,
                            &merged_hashes2,
                            &mut retry_errors,
                            &start,
                        )
                        .await?;
                    // Mark tasks that passed re-verification with a success note
                    self.mark_retry_successes(&retry_files)?;

                    if reverify_failures > 0 {
                        errors.extend(verify_errors);
                        errors.extend(retry_errors);
                        self.emit(OffloadEvent::Warning {
                            message: format!(
                                "{} file(s) still failed after retry verification",
                                reverify_failures
                            ),
                        });
                    }
                } else {
                    errors.extend(verify_errors);
                }
            } else {
                errors.extend(verify_errors);
            }
        }

        // Count actual remaining failures from DB
        let mut failed_count = self.count_failed_tasks()?;
        if self.config.post_verify && failed_count == 0 && !source_files.is_empty() {
            let final_failures = self
                .run_final_destination_guard(&source_files, &copy_hashes, &mut errors, &start)
                .await?;
            if final_failures > 0 {
                failed_count = self.count_failed_tasks()?;
            }
        }

        // ── Transcoding (optional) ──
        if self.config.generate_proxies && failed_count == 0 {
            // Collect all completed files for this job to ensure everything has a proxy
            let all_files = {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT source_path, file_size FROM copy_tasks WHERE job_id = ?1 AND status IN ('completed', 'skipped')",
                )?;
                let rows = stmt.query_map(rusqlite::params![self.config.job_id], |row| {
                    let source_path: String = row.get(0)?;
                    let size: i64 = row.get(1)?;
                    let p = PathBuf::from(&source_path);
                    Ok(SourceFile {
                        rel_path: p
                            .strip_prefix(&self.config.source_path)
                            .map(|rel| {
                                rel.to_string_lossy()
                                    .replace(std::path::MAIN_SEPARATOR, "/")
                            })
                            .unwrap_or_else(|_| {
                                p.file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .to_string()
                            }),
                        abs_path: p,
                        size: size as u64,
                        snapshot: FileSnapshot::read(Path::new(&source_path)).ok(),
                    })
                })?;
                let mut files = Vec::new();
                for f in rows.flatten() {
                    files.push(f);
                }
                files
            };
            self.run_transcoding(&all_files).await?;
        }

        // ── MHL Sealing (optional) — covers ALL completed files in the job ──
        if self.config.generate_mhl && failed_count == 0 {
            self.emit(OffloadEvent::PhaseChanged {
                phase: OffloadPhase::Sealing,
                message: "Generating ASC MHL manifests...".into(),
                name: None,
            });
            // Load all completed tasks from DB to build full hash map and file list
            let (all_files, all_hashes) = {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT source_path, file_size,
                            hash_xxh64, hash_sha256, hash_md5, hash_xxh128, hash_xxh3
                     FROM copy_tasks WHERE job_id = ?1 AND status IN ('completed', 'skipped')",
                )?;
                let mut files: Vec<SourceFile> = Vec::new();
                let mut hashes: HashMap<String, Vec<HashResult>> = HashMap::new();
                let mut seen_sources = std::collections::HashSet::new();
                let rows = stmt.query_map(rusqlite::params![self.config.job_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                    ))
                })?;
                for row in rows {
                    let (source_path, file_size, xxh64, sha256, md5, xxh128, xxh3) = row?;
                    let abs_path = PathBuf::from(&source_path);
                    let rel_path = match abs_path.strip_prefix(&self.config.source_path) {
                        Ok(rel) => rel
                            .to_string_lossy()
                            .replace(std::path::MAIN_SEPARATOR, "/"),
                        Err(_) => continue, // skip mismatched paths
                    };
                    if seen_sources.insert(source_path.clone()) {
                        files.push(SourceFile {
                            rel_path: rel_path.clone(),
                            abs_path,
                            size: file_size as u64,
                            snapshot: FileSnapshot::read(Path::new(&source_path)).ok(),
                        });
                    }
                    if let std::collections::hash_map::Entry::Vacant(e) = hashes.entry(rel_path) {
                        let mut h = Vec::new();
                        for (algo, val) in [
                            (HashAlgorithm::XXH64, &xxh64),
                            (HashAlgorithm::SHA256, &sha256),
                            (HashAlgorithm::MD5, &md5),
                            (HashAlgorithm::XXH128, &xxh128),
                            (HashAlgorithm::XXH3, &xxh3),
                        ] {
                            if let Some(ref hex) = val {
                                h.push(HashResult {
                                    algorithm: algo,
                                    hex_digest: hex.clone(),
                                });
                            }
                        }
                        if !h.is_empty() {
                            e.insert(h);
                        }
                    }
                }
                (files, hashes)
            };
            mhl_paths = self.seal_mhl(&all_files, &all_hashes, &mut errors).await?;
        }

        let cleaned_sidecars = self.cleanup_appledouble_sidecars_in_destinations();
        if cleaned_sidecars > 0 {
            log::info!(
                "Cleaned {} AppleDouble sidecar file(s) from destination(s)",
                cleaned_sidecars
            );
        }

        // ── Cloud Synchronization (optional) ──
        if self.config.cloud_config.enabled && failed_count == 0 && errors.is_empty() {
            self.run_cloud_sync(&mhl_paths).await?;
        }

        // Finalize
        let duration = start.elapsed().as_secs_f64();

        // Check overall job status (including previously completed tasks)
        let (overall_failed, overall_pending) = {
            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
            let progress = checkpoint::get_job_progress(&conn, &self.config.job_id)?;
            (progress.failed, progress.pending)
        };

        // success must incorporate both this round and overall DB state
        let success =
            failed_count == 0 && errors.is_empty() && overall_failed == 0 && overall_pending == 0;

        {
            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
            let status = if success {
                "completed"
            } else {
                "completed_with_errors"
            };
            conn.execute(
                "UPDATE jobs SET status = ?1, updated_at = datetime('now') WHERE id = ?2",
                rusqlite::params![status, self.config.job_id],
            )?;
        }

        self.emit(OffloadEvent::PhaseChanged {
            phase: if success {
                OffloadPhase::Complete
            } else {
                OffloadPhase::Failed
            },
            message: if success {
                format!(
                    "Resume complete: {} files, {} in {:.1}s",
                    total_files,
                    format_bytes(total_bytes),
                    duration
                )
            } else {
                format!(
                    "Resume finished with {} error(s)",
                    errors.len() + failed_count
                )
            },
            name: None,
        });

        let result = OffloadResult {
            job_id: self.config.job_id.clone(),
            success,
            total_files,
            total_bytes,
            failed_files: failed_count,
            duration_secs: duration,
            source_hashes: copy_hashes,
            mhl_paths,
            errors,
        };
        self.emit_completion(&result);
        Ok(result)
    }

    // ── Internal: PreFlight ──────────────────────────────────────────

    /// Scan source directory recursively, respecting MHL ignore patterns.
    /// Uses `file_type()` (lstat) to avoid following symlinks and prevent infinite loops.
    async fn scan_source(&self) -> Result<Vec<SourceFile>> {
        let root = &self.config.source_path;
        let mut files = Vec::new();
        let mut stack = vec![root.clone()];

        let ignore_patterns: Vec<String> = mhl::DEFAULT_IGNORE_PATTERNS
            .iter()
            .map(|s| s.to_string())
            .collect();

        while let Some(dir) = stack.pop() {
            let mut entries = tokio::fs::read_dir(&dir)
                .await
                .with_context(|| format!("Cannot read directory: {:?}", dir))?;

            while let Some(entry) = entries.next_entry().await? {
                let path = entry.path();
                // Use file_type() (lstat) instead of metadata() (stat) to avoid
                // following symlinks, which could cause infinite loops with circular links.
                let file_type = entry.file_type().await?;
                let relative = path.strip_prefix(root)?;
                let rel_path = relative.to_str().with_context(|| {
                    format!(
                        "Path cannot be represented in an MHL manifest: {:?}",
                        relative
                    )
                })?;
                let rel_path = rel_path.replace(std::path::MAIN_SEPARATOR, "/");

                if mhl::should_ignore(&rel_path, &ignore_patterns) {
                    continue;
                }

                if file_type.is_symlink() {
                    // Skip symlinks to avoid circular references
                    continue;
                } else if file_type.is_dir() {
                    stack.push(path);
                } else if file_type.is_file() {
                    // Get metadata for file size (safe: we know it's a regular file)
                    let metadata = entry.metadata().await?;
                    files.push(SourceFile {
                        rel_path,
                        abs_path: path,
                        size: metadata.len(),
                        snapshot: Some(FileSnapshot {
                            size: metadata.len(),
                            modified: metadata.modified().ok(),
                        }),
                    });
                }
            }
        }

        files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        Ok(files)
    }

    fn cleanup_appledouble_sidecars_in_destinations(&self) -> usize {
        self.config
            .dest_paths
            .iter()
            .map(|root| Self::cleanup_appledouble_sidecars(root))
            .sum()
    }

    fn cleanup_appledouble_sidecars(root: &Path) -> usize {
        if !root.exists() {
            return 0;
        }

        let mut removed = 0usize;
        let mut stack = vec![root.to_path_buf()];

        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) => {
                    log::warn!("Cannot scan {:?} for AppleDouble cleanup: {}", dir, e);
                    continue;
                }
            };

            for entry in entries.flatten() {
                let path = entry.path();
                let file_name = entry.file_name();
                let file_name = file_name.to_string_lossy();

                let file_type = match entry.file_type() {
                    Ok(file_type) => file_type,
                    Err(e) => {
                        log::warn!(
                            "Cannot inspect {:?} during AppleDouble cleanup: {}",
                            path,
                            e
                        );
                        continue;
                    }
                };

                if file_type.is_dir() {
                    stack.push(path);
                } else if file_type.is_file() && file_name.starts_with("._") {
                    match std::fs::remove_file(&path) {
                        Ok(()) => removed += 1,
                        Err(e) => log::warn!("Cannot remove AppleDouble sidecar {:?}: {}", path, e),
                    }
                }
            }
        }

        removed
    }

    /// Check all destinations have enough space.
    async fn preflight_space_check(&self, files: &[SourceFile]) -> Result<()> {
        let total_size: u64 = files.iter().map(|f| f.size).sum();

        for dest in &self.config.dest_paths {
            if !dest.exists() {
                tokio::fs::create_dir_all(dest)
                    .await
                    .with_context(|| format!("Cannot create destination: {:?}", dest))?;
            }

            let space = volume::get_volume_space(dest)?;
            if space.available_bytes < total_size {
                bail!(
                    "Insufficient space on {:?}: {} available, {} required",
                    dest,
                    format_bytes(space.available_bytes),
                    format_bytes(total_size)
                );
            }
        }
        Ok(())
    }

    /// Create job + copy_task records in SQLite.
    fn create_db_records(&self, files: &[SourceFile]) -> Result<()> {
        let mut source_task_map: Vec<(std::path::PathBuf, Vec<String>)> = Vec::new();

        let camera_info = crate::camera::identify_camera(&self.config.source_path);
        {
            let mut connection = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;

            // A recoverable job must include its complete task inventory.
            let transaction = connection.transaction()?;

            // Serialize offload config for re-run support
            let config_json = serde_json::to_string(&self.config).ok();

            checkpoint::create_job(
                &transaction,
                &self.config.job_id,
                &self.config.job_name,
                self.config.source_path.to_string_lossy().as_ref(),
                config_json.as_deref(),
            )?;

            if let Err(e) = transaction.execute(
                "UPDATE jobs SET camera_brand = ?1, camera_model = ?2, reel_name = ?3,
                 clip_count = ?4, first_clip = ?5, last_clip = ?6
                 WHERE id = ?7",
                rusqlite::params![
                    camera_info.brand,
                    camera_info.model,
                    camera_info.reel_name,
                    camera_info.clip_count,
                    camera_info.first_clip,
                    camera_info.last_clip,
                    self.config.job_id,
                ],
            ) {
                log::warn!("Could not persist camera metadata for rushes log: {}", e);
            }

            // Track task IDs per source file for metadata update.
            for file in files {
                let mut task_ids_for_file = Vec::new();
                for dest_root in &self.config.dest_paths {
                    let dest_file = dest_root.join(&file.rel_path);
                    let task_id = uuid::Uuid::new_v4().to_string();
                    checkpoint::insert_task(
                        &transaction,
                        &task_id,
                        &self.config.job_id,
                        file.abs_path.to_string_lossy().as_ref(),
                        dest_file.to_string_lossy().as_ref(),
                        file.size,
                    )?;
                    task_ids_for_file.push(task_id);
                }
                if crate::camera::metadata::is_video_file(&file.abs_path) {
                    source_task_map.push((file.abs_path.clone(), task_ids_for_file));
                }
            }
            transaction.commit()?;
        }

        // Extract media metadata for video files sequentially to prevent database
        // lock contention from massive thread spawning.
        if !source_task_map.is_empty() {
            log::info!(
                "Extracting media metadata for {} video files...",
                source_task_map.len()
            );
            let thumb_cache = (!self.config.app_data_dir.as_os_str().is_empty())
                .then(|| self.config.app_data_dir.join("thumbnails"));
            let Some(ffprobe) = crate::camera::metadata::find_ffprobe() else {
                return Ok(());
            };
            for (source_path, task_ids) in &source_task_map {
                let meta = crate::camera::metadata::probe_with_ffprobe(
                    &ffprobe,
                    source_path,
                    thumb_cache.as_deref(),
                );
                if meta.resolution.is_some()
                    || meta.codec.is_some()
                    || meta.thumbnail_path.is_some()
                {
                    // Update DB (short-lived lock per file)
                    if let Ok(conn) = self.db.lock() {
                        for task_id in task_ids {
                            let _ = checkpoint::update_task_media_metadata(&conn, task_id, &meta);
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn validate_source_snapshot(&self, file: &SourceFile, stage: &str) -> Result<()> {
        let Some(expected) = &file.snapshot else {
            return Ok(());
        };

        let current = match FileSnapshot::read(&file.abs_path) {
            Ok(snapshot) => snapshot,
            Err(e) => {
                let msg = format!(
                    "Source changed during {}: {} is no longer accessible ({})",
                    stage, file.rel_path, e
                );
                self.mark_tasks_failed_for_source(file, &msg)?;
                bail!(msg);
            }
        };

        if let Some(detail) = expected.mismatch_detail(&current) {
            let msg = format!(
                "Source changed during {}: {} ({})",
                stage, file.rel_path, detail
            );
            self.mark_tasks_failed_for_source(file, &msg)?;
            bail!(msg);
        }

        Ok(())
    }

    async fn validate_source_tree_snapshot(&self, files: &[SourceFile], stage: &str) -> Result<()> {
        let expected = Self::source_tree_index(files);
        let current_files = self
            .scan_source()
            .await
            .with_context(|| format!("Cannot re-scan source during {}", stage))?;
        let current = Self::source_tree_index(&current_files);

        let mut differences = Vec::new();

        for (rel_path, expected_snapshot) in &expected {
            match current.get(rel_path) {
                Some(current_snapshot) => {
                    if let Some(detail) = expected_snapshot.mismatch_detail(current_snapshot) {
                        differences.push(format!("{} {}", rel_path, detail));
                    }
                }
                None => differences.push(format!("{} missing", rel_path)),
            }
        }

        for rel_path in current.keys() {
            if !expected.contains_key(rel_path) {
                differences.push(format!("{} appeared", rel_path));
            }
        }

        if differences.is_empty() {
            return Ok(());
        }

        differences.sort();
        let shown = differences
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        let suffix = if differences.len() > 5 {
            format!("; plus {} more change(s)", differences.len() - 5)
        } else {
            String::new()
        };
        let msg = format!("Source changed during {}: {}{}", stage, shown, suffix);

        for file in files {
            self.mark_tasks_failed_for_source(file, &msg)?;
        }

        bail!(msg)
    }

    fn source_tree_index(files: &[SourceFile]) -> BTreeMap<String, FileSnapshot> {
        files
            .iter()
            .filter_map(|file| {
                file.snapshot
                    .clone()
                    .map(|snapshot| (file.rel_path.clone(), snapshot))
            })
            .collect()
    }

    fn all_tasks_failed_for_source(&self, file: &SourceFile) -> Result<bool> {
        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
        let (total, failed): (i64, i64) = conn.query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END), 0)
             FROM copy_tasks WHERE job_id = ?1 AND source_path = ?2 AND status != 'skipped'",
            rusqlite::params![self.config.job_id, file.abs_path.to_string_lossy().as_ref()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(total > 0 && failed == total)
    }

    // ── Internal: Source Verify ───────────────────────────────────────

    /// Hash every source file. Returns map: rel_path → hashes.
    /// Supports pause/cancel checks between files and emits per-file progress.
    async fn hash_source_files(
        &self,
        files: &[SourceFile],
        workflow_start: &Instant,
    ) -> Result<HashMap<String, Vec<HashResult>>> {
        let mut map = HashMap::new();
        let cfg = HashEngineConfig {
            algorithms: self.config.hash_algorithms.clone(),
            buffer_size: self.config.buffer_size,
        };
        let total_files = files.len();
        let total_bytes: u64 = files.iter().map(|f| f.size).sum();
        let mut completed_bytes: u64 = 0;

        for (i, file) in files.iter().enumerate() {
            // Check pause/cancel between files
            self.check_cancelled()?;
            self.check_paused().await?;

            let file_msg = format!("Hashing ({}/{}) {}...", i + 1, total_files, file.rel_path);
            if let Err(e) = self.validate_source_snapshot(file, "source verification") {
                self.emit(OffloadEvent::Warning {
                    message: e.to_string(),
                });
                completed_bytes += file.size;
                continue;
            }

            // Set up intra-file progress reporting for live UI metrics.
            let event_tx = self.event_tx.clone();
            let file_completed_bytes = completed_bytes;
            let progress_total_files = total_files;
            let progress_file_index = i;
            let progress_start = *workflow_start;
            let progress_msg = file_msg.clone();
            let last_progress_emit = std::sync::Mutex::new(Instant::now() - PROGRESS_EMIT_INTERVAL);
            let progress_callback = move |file_bytes_hashed: u64, _file_total: u64| {
                let mut last = last_progress_emit.lock().unwrap_or_else(|e| e.into_inner());
                if last.elapsed() >= PROGRESS_EMIT_INTERVAL {
                    let current_total = file_completed_bytes + file_bytes_hashed;
                    event_tx
                        .send(OffloadEvent::JobProgress {
                            completed_files: progress_file_index,
                            total_files: progress_total_files,
                            completed_bytes: current_total,
                            total_bytes,
                            phase: OffloadPhase::SourceVerify,
                            elapsed_secs: progress_start.elapsed().as_secs_f64(),
                            message: Some(progress_msg.clone()),
                        })
                        .ok();
                    *last = Instant::now();
                }
            };

            let hash_control = hash_engine::HashControl {
                cancel_flag: Some(self.cancel.as_atomic()),
                pause_flag: Some(self.pause.as_atomic()),
                on_progress: Some(&progress_callback),
            };
            let hashes = match hash_engine::hash_file_with_control(
                &file.abs_path,
                &cfg,
                &hash_control,
            )
            .await
            {
                Ok(hashes) => hashes,
                Err(e) => {
                    if e.to_string().contains("cancelled by user") {
                        return Err(e);
                    }
                    let msg = format!("Failed to hash source {}: {}", file.rel_path, e);
                    self.mark_tasks_failed_for_source(file, &msg)?;
                    self.emit(OffloadEvent::Warning { message: msg });
                    completed_bytes += file.size;
                    continue;
                }
            };
            if let Err(e) = self.validate_source_snapshot(file, "source verification") {
                self.emit(OffloadEvent::Warning {
                    message: e.to_string(),
                });
                completed_bytes += file.size;
                continue;
            }

            completed_bytes += file.size;

            self.emit(OffloadEvent::SourceHashCompleted {
                rel_path: file.rel_path.clone(),
                hashes: hashes.clone(),
                file_index: i,
                total_files,
            });

            // Emit JobProgress after file completion
            self.emit(OffloadEvent::JobProgress {
                completed_files: i + 1,
                total_files,
                completed_bytes,
                total_bytes,
                phase: OffloadPhase::SourceVerify,
                elapsed_secs: workflow_start.elapsed().as_secs_f64(),
                message: Some(file_msg),
            });

            map.insert(file.rel_path.clone(), hashes);
        }
        Ok(map)
    }

    // ── Internal: Retry / Failure Helpers ───────────────────────────

    /// Count **source files** that still have at least one `failed` task (authoritative from DB).
    /// This counts distinct source files, not individual tasks — so it's on the same
    /// dimension as `total_files` (source file count) for the Complete event.
    fn count_failed_tasks(&self) -> Result<usize> {
        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(DISTINCT source_path) FROM copy_tasks WHERE job_id = ?1 AND status = 'failed'",
            rusqlite::params![self.config.job_id],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Prepare for retry: reset failed tasks to pending, delete corrupt dest files,
    /// and return the list of source files that need re-copying.
    fn prepare_retry_files(&self, all_source_files: &[SourceFile]) -> Result<Vec<SourceFile>> {
        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
        let all_failed_tasks = checkpoint::get_interrupted_tasks(&conn, &self.config.job_id)?;

        // Filter out tasks that have already exceeded max_retries
        let max = self.config.max_retries as i32;
        let total_failed = all_failed_tasks.len();
        let failed_tasks: Vec<_> = all_failed_tasks
            .into_iter()
            .filter(|t| t.retry_count < max)
            .collect();

        if failed_tasks.len() < total_failed {
            let skipped = total_failed - failed_tasks.len();
            self.emit(OffloadEvent::Warning {
                message: format!(
                    "{} task(s) exceeded max retry limit ({}) and will not be retried",
                    skipped, self.config.max_retries
                ),
            });
        }

        // Reset retryable tasks to pending and clean up corrupt/tmp files
        let mut failed_source_paths = std::collections::HashSet::new();
        for task in &failed_tasks {
            checkpoint::update_task_status(&conn, &task.task_id, checkpoint::STATUS_PENDING)?;
            failed_source_paths.insert(task.source_path.clone());

            // Delete corrupt destination file so copy won't skip it via SkipIfVerified
            let dest = Path::new(&task.dest_path);
            if dest.exists() {
                std::fs::remove_file(dest).ok();
            }
            // Clean up .tmp files
            let tmp = copy_engine::atomic_writer::AtomicWriter::temp_path_for(dest);
            if tmp.exists() {
                std::fs::remove_file(&tmp).ok();
            }
        }

        // Build source file list from only the files that have failed tasks
        let retry_files: Vec<SourceFile> = all_source_files
            .iter()
            .filter(|f| failed_source_paths.contains(&*f.abs_path.to_string_lossy()))
            .cloned()
            .collect();

        Ok(retry_files)
    }

    /// After re-verification of retried files, mark tasks that now have
    /// `completed` status with a retry success note in `retry_note`.
    /// Only annotates tasks that have a `retry_note` (i.e. were previously failed).
    fn mark_retry_successes(&self, retry_files: &[SourceFile]) -> Result<()> {
        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
        for file in retry_files {
            let source_str = file.abs_path.to_string_lossy();
            // Find all tasks for this source file that are now completed AND have a previous retry_note
            let mut stmt = conn.prepare(
                "SELECT id FROM copy_tasks
                 WHERE job_id = ?1 AND source_path = ?2
                 AND status = 'completed' AND retry_note IS NOT NULL",
            )?;
            let task_ids: Vec<String> = stmt
                .query_map(
                    rusqlite::params![self.config.job_id, source_str.as_ref()],
                    |row| row.get(0),
                )?
                .filter_map(|r| r.ok())
                .collect();

            for tid in task_ids {
                checkpoint::append_retry_success(&conn, &tid)?;
            }
        }
        Ok(())
    }

    async fn run_final_destination_guard(
        &self,
        files: &[SourceFile],
        source_hashes: &HashMap<String, Vec<HashResult>>,
        errors: &mut Vec<String>,
        workflow_start: &Instant,
    ) -> Result<usize> {
        self.emit(OffloadEvent::PhaseChanged {
            phase: OffloadPhase::Verifying,
            message: "Final destination consistency check...".into(),
            name: None,
        });

        let mut final_errors = Vec::new();
        let failures = self
            .verify_destinations(files, source_hashes, &mut final_errors, workflow_start)
            .await?;
        if failures > 0 {
            errors.extend(final_errors);
            self.emit(OffloadEvent::Warning {
                message: format!(
                    "{} destination file(s) failed final consistency check",
                    failures
                ),
            });
        }
        Ok(failures)
    }

    // ── Internal: Copy ───────────────────────────────────────────────

    /// Copy every source file to all destinations. Returns (inline hashes, failed task count).
    /// Supports chunk-level pause/cancel and intra-file progress reporting.
    async fn copy_all_files(
        &self,
        files: &[SourceFile],
        start: &Instant,
        total_bytes: u64,
        force_overwrite: bool,
    ) -> Result<(HashMap<String, Vec<HashResult>>, usize)> {
        let mut copy_hashes: HashMap<String, Vec<HashResult>> = HashMap::new();
        let mut completed_bytes: u64 = 0;
        let mut copy_failed_count: usize = 0;
        let mut consecutive_all_dest_failures: usize = 0;
        let total_files = files.len();
        // Scale total by destination count so speed reflects actual write throughput
        let dest_count = self.config.dest_paths.len() as u64;
        let effective_total = total_bytes * dest_count.max(1);

        let copy_config = CopyEngineConfig {
            buffer_size: self.config.buffer_size,
            max_retries: self.config.max_retries,
            cascading_enabled: false,
            hash_algorithms: self.config.hash_algorithms.clone(),
            conflict_policy: if force_overwrite {
                copy_engine::FileConflictPolicy::Overwrite
            } else {
                copy_engine::FileConflictPolicy::SkipIfVerified
            },
        };

        for (i, file) in files.iter().enumerate() {
            if self.all_tasks_failed_for_source(file)? {
                completed_bytes += file.size * dest_count;
                continue;
            }

            if let Err(e) = self.validate_source_snapshot(file, "copy") {
                self.emit(OffloadEvent::Warning {
                    message: e.to_string(),
                });
                copy_failed_count += self.config.dest_paths.len();
                completed_bytes += file.size * dest_count;
                continue;
            }

            // Apply conflict resolutions to destination paths
            let mut dest_files: Vec<PathBuf> = Vec::new();
            let mut has_overwrite = false;

            for d in &self.config.dest_paths {
                let dest = d.join(&file.rel_path);
                let key = format!("{}::{}", file.rel_path, dest.to_string_lossy());
                match self.config.conflict_resolutions.get(&key) {
                    Some(ConflictAction::Skip) => {
                        // Skip this destination for this file — mark task in DB
                        {
                            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                            let task_id: Option<String> = conn
                                .query_row(
                                    "SELECT id FROM copy_tasks
                                     WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                                    rusqlite::params![
                                        self.config.job_id,
                                        file.abs_path.to_string_lossy().as_ref(),
                                        dest.to_string_lossy().as_ref(),
                                    ],
                                    |row| row.get(0),
                                )
                                .ok();
                            if let Some(tid) = task_id {
                                checkpoint::update_task_skipped(
                                    &conn,
                                    &tid,
                                    &checkpoint::TaskHashes::default(),
                                )?;
                            }
                        }
                        self.emit(OffloadEvent::FileSkipped {
                            rel_path: file.rel_path.clone(),
                            reason: format!(
                                "skipped by user ({})",
                                d.file_name().unwrap_or_default().to_string_lossy()
                            ),
                        });
                        continue;
                    }
                    Some(ConflictAction::Overwrite) => {
                        has_overwrite = true;
                        dest_files.push(dest);
                    }
                    Some(ConflictAction::KeepBoth) => {
                        // Rename: file.ext → file_copy.ext (or file_copy_2.ext if that exists)
                        let renamed = generate_keep_both_path(&dest);
                        // Update DB record to match the renamed destination path
                        {
                            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                            conn.execute(
                                "UPDATE copy_tasks SET dest_path = ?1, updated_at = datetime('now')
                                 WHERE job_id = ?2 AND source_path = ?3 AND dest_path = ?4",
                                rusqlite::params![
                                    renamed.to_string_lossy().as_ref(),
                                    self.config.job_id,
                                    file.abs_path.to_string_lossy().as_ref(),
                                    dest.to_string_lossy().as_ref(),
                                ],
                            )?;
                        }
                        dest_files.push(renamed);
                    }
                    None => {
                        // No conflict resolution — copy normally
                        dest_files.push(dest);
                    }
                }
            }

            if dest_files.is_empty() {
                // All destinations were skipped for this file
                completed_bytes += file.size * dest_count;
                self.emit(OffloadEvent::FileCopyCompleted {
                    rel_path: file.rel_path.clone(),
                    file_size: file.size,
                    hashes: vec![],
                    file_index: i,
                    total_files,
                });
                self.emit(OffloadEvent::JobProgress {
                    completed_files: i + 1,
                    total_files,
                    completed_bytes,
                    total_bytes: effective_total,
                    phase: OffloadPhase::Copying,
                    elapsed_secs: start.elapsed().as_secs_f64(),
                    message: None,
                });
                continue;
            }

            // If any destination has Overwrite resolution, use Overwrite policy for the multi-copy.
            // This is safe because: Skip dests are already removed, KeepBoth dests are renamed,
            // and remaining non-conflict dests won't have matching files to overwrite.
            let file_copy_config = if has_overwrite {
                CopyEngineConfig {
                    conflict_policy: copy_engine::FileConflictPolicy::Overwrite,
                    ..copy_config.clone()
                }
            } else {
                copy_config.clone()
            };

            // Build per-file status message (sent via JobProgress, not PhaseChanged)
            // Use last 2 path segments for dest display (e.g. "Volumes/SHUTTLE_01")
            let dest_names: Vec<String> = self
                .config
                .dest_paths
                .iter()
                .map(|d| {
                    let comps: Vec<&str> = d
                        .components()
                        .filter_map(|c| c.as_os_str().to_str())
                        .collect();
                    let n = comps.len();
                    if n >= 2 {
                        format!("{}/{}", comps[n - 2], comps[n - 1])
                    } else {
                        d.to_string_lossy().to_string()
                    }
                })
                .collect();
            let file_msg = format!(
                "Copying ({}/{}) {} → {}",
                i + 1,
                total_files,
                file.rel_path,
                dest_names.join(", ")
            );

            self.emit(OffloadEvent::FileCopyStarted {
                rel_path: file.rel_path.clone(),
                file_size: file.size,
                dest_count: dest_files.len(),
            });

            // Mark tasks as copying in DB
            {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                for dest in &dest_files {
                    conn.execute(
                        "UPDATE copy_tasks SET status = ?1, updated_at = datetime('now')
                         WHERE job_id = ?2 AND source_path = ?3 AND dest_path = ?4",
                        rusqlite::params![
                            STATUS_COPYING,
                            self.config.job_id,
                            file.abs_path.to_string_lossy().as_ref(),
                            dest.to_string_lossy().as_ref(),
                        ],
                    )?;
                }
            } // lock released

            // Account for skipped destinations upfront for smooth progress
            let file_dest_count = dest_files.len() as u64;
            let skipped_dests = dest_count - file_dest_count;
            completed_bytes += file.size * skipped_dests;

            // Set up intra-file progress reporting for live UI metrics.
            let event_tx = self.event_tx.clone();
            let file_completed_bytes = completed_bytes;
            let progress_total_files = total_files;
            let progress_file_index = i;
            let progress_start = *start;
            let progress_msg = file_msg.clone();
            let progress_effective_total = effective_total;
            let last_progress_emit = std::sync::Mutex::new(Instant::now() - PROGRESS_EMIT_INTERVAL);
            let progress_callback = move |file_bytes_written: u64, _file_total: u64| {
                let mut last = last_progress_emit.lock().unwrap_or_else(|e| e.into_inner());
                if last.elapsed() >= PROGRESS_EMIT_INTERVAL {
                    // Scale by destination count to reflect actual write throughput
                    let current_total = file_completed_bytes + file_bytes_written * file_dest_count;
                    event_tx
                        .send(OffloadEvent::JobProgress {
                            completed_files: progress_file_index,
                            total_files: progress_total_files,
                            completed_bytes: current_total,
                            total_bytes: progress_effective_total,
                            phase: OffloadPhase::Copying,
                            elapsed_secs: progress_start.elapsed().as_secs_f64(),
                            message: Some(progress_msg.clone()),
                        })
                        .ok();
                    *last = Instant::now();
                }
            };

            let control = copy_engine::CopyControl {
                cancel_flag: Some(self.cancel.as_atomic()),
                pause_flag: Some(self.pause.as_atomic()),
                on_progress: Some(Box::new(progress_callback)),
            };

            // Read source once → write to all destinations
            let copy_ok = match copy_engine::copy_file_multi(
                &file.abs_path,
                &dest_files,
                &file_copy_config,
                &control,
            )
            .await
            {
                Ok(results) => {
                    // Check if all results are skipped
                    let all_skipped = results.iter().all(|r| r.skipped);

                    if all_skipped {
                        // All destinations verified identical by hash — compute full
                        // hashes (XXH64, SHA256, etc.) for DB/MHL and post-verify.
                        let hash_cfg = hash_engine::HashEngineConfig {
                            algorithms: self.config.hash_algorithms.clone(),
                            buffer_size: self.config.buffer_size,
                        };
                        let skip_hashes = hash_engine::hash_file(&file.abs_path, &hash_cfg).await;
                        let task_hashes = match &skip_hashes {
                            Ok(h) => {
                                copy_hashes.insert(file.rel_path.clone(), h.clone());
                                extract_task_hashes(h)
                            }
                            Err(_) => TaskHashes::default(),
                        };

                        self.emit(OffloadEvent::FileSkipped {
                            rel_path: file.rel_path.clone(),
                            reason: "verified identical (hash match)".into(),
                        });
                        // Mark tasks as skipped with hashes for MHL/reports
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        for r in &results {
                            let task_id: Option<String> = conn
                                .query_row(
                                    "SELECT id FROM copy_tasks
                                     WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                                    rusqlite::params![
                                        self.config.job_id,
                                        file.abs_path.to_string_lossy().as_ref(),
                                        r.dest_path.to_string_lossy().as_ref(),
                                    ],
                                    |row| row.get(0),
                                )
                                .ok();
                            if let Some(tid) = task_id {
                                checkpoint::update_task_skipped(&conn, &tid, &task_hashes)?;
                            }
                        }
                    } else {
                        // At least some files were actually copied
                        if let Some(first_copied) = results.iter().find(|r| !r.skipped) {
                            copy_hashes
                                .insert(file.rel_path.clone(), first_copied.hash_results.clone());
                        }

                        // Count per-destination failures
                        let non_skipped: Vec<_> = results.iter().filter(|r| !r.skipped).collect();
                        let file_failures = non_skipped.iter().filter(|r| !r.success).count();
                        copy_failed_count += file_failures;

                        // Emit warnings for failed destinations
                        for r in non_skipped.iter().filter(|r| !r.success) {
                            self.emit(OffloadEvent::Warning {
                                message: format!(
                                    "Copy failed for {}: {}",
                                    file.rel_path,
                                    r.error.as_deref().unwrap_or("Unknown error")
                                ),
                            });
                        }

                        // Track consecutive all-destination failures for early abort
                        let all_non_skipped_failed =
                            !non_skipped.is_empty() && non_skipped.iter().all(|r| !r.success);
                        if all_non_skipped_failed {
                            consecutive_all_dest_failures += 1;
                        } else {
                            consecutive_all_dest_failures = 0;
                        }

                        // Update each per-destination task in DB
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        // For skipped dests, use the hashes from a copied dest (if any)
                        let skip_task_hashes = results
                            .iter()
                            .find(|r| !r.skipped && r.success)
                            .map(|r| extract_task_hashes(&r.hash_results))
                            .unwrap_or_default();

                        for r in &results {
                            if r.skipped {
                                // Mark skipped task with hashes (from copied sibling)
                                let task_id: Option<String> = conn
                                    .query_row(
                                        "SELECT id FROM copy_tasks
                                         WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                                        rusqlite::params![
                                            self.config.job_id,
                                            file.abs_path.to_string_lossy().as_ref(),
                                            r.dest_path.to_string_lossy().as_ref(),
                                        ],
                                        |row| row.get(0),
                                    )
                                    .ok();
                                if let Some(tid) = task_id {
                                    checkpoint::update_task_skipped(
                                        &conn,
                                        &tid,
                                        &skip_task_hashes,
                                    )?;
                                }
                                continue;
                            }

                            let hashes = extract_task_hashes(&r.hash_results);

                            let task_id: Option<String> = conn
                                .query_row(
                                    "SELECT id FROM copy_tasks
                                     WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                                    rusqlite::params![
                                        self.config.job_id,
                                        file.abs_path.to_string_lossy().as_ref(),
                                        r.dest_path.to_string_lossy().as_ref(),
                                    ],
                                    |row| row.get(0),
                                )
                                .ok();

                            if let Some(tid) = task_id {
                                if r.success {
                                    checkpoint::update_task_completed(&conn, &tid, &hashes)?;
                                } else {
                                    checkpoint::update_task_failed(
                                        &conn,
                                        &tid,
                                        r.error.as_deref().unwrap_or("Unknown copy error"),
                                    )?;
                                }
                            }
                        }
                    }
                    if let Err(e) = self.validate_source_snapshot(file, "copy completion") {
                        self.emit(OffloadEvent::Warning {
                            message: e.to_string(),
                        });
                        copy_failed_count += dest_files.len();
                        false
                    } else {
                        true
                    }
                }
                Err(e) => {
                    // If cancelled, propagate the error immediately
                    let err_str = e.to_string();
                    if err_str.contains("cancelled by user") {
                        return Err(e);
                    }

                    self.emit(OffloadEvent::Warning {
                        message: format!("Copy failed for {}: {}", file.rel_path, e),
                    });
                    // Count all destinations as failed
                    copy_failed_count += dest_files.len();
                    consecutive_all_dest_failures += 1;
                    // Mark all tasks for this file as failed
                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                    for dest in &dest_files {
                        let task_id: Option<String> = conn
                            .query_row(
                                "SELECT id FROM copy_tasks
                                 WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                                rusqlite::params![
                                    self.config.job_id,
                                    file.abs_path.to_string_lossy().as_ref(),
                                    dest.to_string_lossy().as_ref(),
                                ],
                                |row| row.get(0),
                            )
                            .ok();
                        if let Some(tid) = task_id {
                            checkpoint::update_task_failed(&conn, &tid, &e.to_string())?;
                        }
                    }
                    false
                }
            };

            // Only count completed bytes for successful copies (avoid inflated progress)
            // Scale by active dest count (skipped dests already accounted for above)
            if copy_ok {
                completed_bytes += file.size * file_dest_count;
            }

            self.emit(OffloadEvent::FileCopyCompleted {
                rel_path: file.rel_path.clone(),
                file_size: file.size,
                hashes: copy_hashes.get(&file.rel_path).cloned().unwrap_or_default(),
                file_index: i,
                total_files,
            });

            self.emit(OffloadEvent::JobProgress {
                completed_files: i + 1,
                total_files,
                completed_bytes,
                total_bytes: effective_total,
                phase: OffloadPhase::Copying,
                elapsed_secs: start.elapsed().as_secs_f64(),
                message: Some(file_msg),
            });

            // Early abort: if ALL destinations failed for 3+ consecutive files,
            // the destination is likely disconnected — stop wasting time
            if consecutive_all_dest_failures >= 3 {
                self.emit(OffloadEvent::Warning {
                    message: "Destination appears unavailable (3+ consecutive failures). Aborting copy phase.".into(),
                });
                break;
            }

            // Check for pause/cancel after each file (chunk-level checks also in copy_engine)
            self.check_paused().await?;
        }

        Ok((copy_hashes, copy_failed_count))
    }

    // ── Internal: Cascade Copy ─────────────────────────────────────────

    /// Phase 3a (cascade mode): Copy source files to the PRIMARY destination only.
    /// Returns (inline hashes, failed task count).
    async fn copy_to_primary(
        &self,
        files: &[SourceFile],
        start: &Instant,
        total_bytes: u64,
    ) -> Result<(HashMap<String, Vec<HashResult>>, usize)> {
        let primary_dest = &self.config.dest_paths[0];
        let mut copy_hashes: HashMap<String, Vec<HashResult>> = HashMap::new();
        let mut completed_bytes: u64 = 0;
        let mut copy_failed_count: usize = 0;
        let mut consecutive_failures: usize = 0;
        let total_files = files.len();

        // Use Overwrite policy for cascade primary copy. Since we verify
        // the primary destination explicitly (via verify_single_dest) before
        // releasing the source card, SkipIfVerified is redundant and causes
        // hangs on slow network sources (it silently hashes the source file
        // over the network to check if the existing copy is identical).
        let copy_config = CopyEngineConfig {
            buffer_size: self.config.buffer_size,
            max_retries: self.config.max_retries,
            cascading_enabled: true,
            hash_algorithms: self.config.hash_algorithms.clone(),
            conflict_policy: copy_engine::FileConflictPolicy::Overwrite,
        };

        for (i, file) in files.iter().enumerate() {
            if self.all_tasks_failed_for_source(file)? {
                completed_bytes += file.size;
                continue;
            }

            if let Err(e) = self.validate_source_snapshot(file, "primary copy") {
                self.emit(OffloadEvent::Warning {
                    message: e.to_string(),
                });
                copy_failed_count += 1;
                consecutive_failures += 1;
                completed_bytes += file.size;
                continue;
            }

            // Apply conflict resolution for primary destination
            let raw_dest = primary_dest.join(&file.rel_path);
            let key = format!("{}::{}", file.rel_path, raw_dest.to_string_lossy());
            let dest_file = match self.config.conflict_resolutions.get(&key) {
                Some(ConflictAction::Skip) => {
                    self.emit(OffloadEvent::FileSkipped {
                        rel_path: file.rel_path.clone(),
                        reason: format!(
                            "skipped by user ({})",
                            primary_dest
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                        ),
                    });
                    // Mark task as skipped in DB (not completed — file was not copied)
                    {
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        let task_id: Option<String> = conn
                            .query_row(
                                "SELECT id FROM copy_tasks
                                 WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                                rusqlite::params![
                                    self.config.job_id,
                                    file.abs_path.to_string_lossy().as_ref(),
                                    raw_dest.to_string_lossy().as_ref(),
                                ],
                                |row| row.get(0),
                            )
                            .ok();
                        if let Some(tid) = task_id {
                            checkpoint::update_task_skipped(
                                &conn,
                                &tid,
                                &checkpoint::TaskHashes::default(),
                            )?;
                        }
                    }
                    completed_bytes += file.size;
                    self.emit(OffloadEvent::JobProgress {
                        completed_files: i + 1,
                        total_files,
                        completed_bytes,
                        total_bytes,
                        phase: OffloadPhase::Copying,
                        elapsed_secs: start.elapsed().as_secs_f64(),
                        message: None,
                    });
                    self.check_paused().await?;
                    continue;
                }
                Some(ConflictAction::KeepBoth) => {
                    let renamed = generate_keep_both_path(&raw_dest);
                    {
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        conn.execute(
                            "UPDATE copy_tasks SET dest_path = ?1, updated_at = datetime('now')
                             WHERE job_id = ?2 AND source_path = ?3 AND dest_path = ?4",
                            rusqlite::params![
                                renamed.to_string_lossy().as_ref(),
                                self.config.job_id,
                                file.abs_path.to_string_lossy().as_ref(),
                                raw_dest.to_string_lossy().as_ref(),
                            ],
                        )?;
                    }
                    renamed
                }
                Some(ConflictAction::Overwrite) | None => raw_dest,
            };

            self.emit(OffloadEvent::FileCopyStarted {
                rel_path: file.rel_path.clone(),
                file_size: file.size,
                dest_count: 1,
            });

            // Mark task as copying
            {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                conn.execute(
                    "UPDATE copy_tasks SET status = ?1, updated_at = datetime('now')
                     WHERE job_id = ?2 AND source_path = ?3 AND dest_path = ?4",
                    rusqlite::params![
                        STATUS_COPYING,
                        self.config.job_id,
                        file.abs_path.to_string_lossy().as_ref(),
                        dest_file.to_string_lossy().as_ref(),
                    ],
                )?;
            }

            // Use Overwrite policy if conflict resolution chose overwrite
            let effective_config = if matches!(
                self.config.conflict_resolutions.get(&key),
                Some(ConflictAction::Overwrite)
            ) {
                CopyEngineConfig {
                    conflict_policy: copy_engine::FileConflictPolicy::Overwrite,
                    ..copy_config.clone()
                }
            } else {
                copy_config.clone()
            };

            // Intra-file progress callback so UI shows progress during large files
            let event_tx = self.event_tx.clone();
            let base_completed = completed_bytes;
            let start_clone = *start;
            let rel_path_for_progress = file.rel_path.clone();
            let total_files_for_progress = total_files;
            let fi_for_progress = i;
            let total_bytes_for_progress = total_bytes;
            let last_emit_time = std::sync::Mutex::new(Instant::now() - PROGRESS_EMIT_INTERVAL);
            let progress_cb = move |bytes_copied: u64, _file_total: u64| {
                let mut last = last_emit_time.lock().unwrap_or_else(|e| e.into_inner());
                if last.elapsed() >= PROGRESS_EMIT_INTERVAL {
                    event_tx
                        .send(OffloadEvent::JobProgress {
                            completed_files: fi_for_progress,
                            total_files: total_files_for_progress,
                            completed_bytes: base_completed + bytes_copied,
                            total_bytes: total_bytes_for_progress,
                            phase: OffloadPhase::Copying,
                            elapsed_secs: start_clone.elapsed().as_secs_f64(),
                            message: Some(format!(
                                "Copying ({}/{}) {}...",
                                fi_for_progress + 1,
                                total_files_for_progress,
                                rel_path_for_progress
                            )),
                        })
                        .ok();
                    *last = Instant::now();
                }
            };

            let control = copy_engine::CopyControl {
                cancel_flag: Some(self.cancel.as_atomic()),
                pause_flag: Some(self.pause.as_atomic()),
                on_progress: Some(Box::new(progress_cb)),
            };

            match copy_engine::copy_file_single(
                &file.abs_path,
                &dest_file,
                &effective_config,
                &control,
            )
            .await
            {
                Ok(result) => {
                    if result.success {
                        copy_hashes.insert(file.rel_path.clone(), result.hash_results.clone());
                        consecutive_failures = 0;
                    } else {
                        copy_failed_count += 1;
                        consecutive_failures += 1;
                        self.emit(OffloadEvent::Warning {
                            message: format!(
                                "Primary copy failed for {}: {}",
                                file.rel_path,
                                result.error.as_deref().unwrap_or("Unknown error")
                            ),
                        });
                    }

                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                    let hashes = extract_task_hashes(&result.hash_results);

                    let task_id: Option<String> = conn
                        .query_row(
                            "SELECT id FROM copy_tasks
                             WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                            rusqlite::params![
                                self.config.job_id,
                                file.abs_path.to_string_lossy().as_ref(),
                                dest_file.to_string_lossy().as_ref(),
                            ],
                            |row| row.get(0),
                        )
                        .ok();

                    if let Some(tid) = task_id {
                        if result.success {
                            checkpoint::update_task_completed(&conn, &tid, &hashes)?;
                        } else {
                            checkpoint::update_task_failed(
                                &conn,
                                &tid,
                                result.error.as_deref().unwrap_or("Unknown copy error"),
                            )?;
                        }
                    }
                }
                Err(e) => {
                    // Check if cancelled — propagate immediately
                    let err_str = e.to_string();
                    if err_str.contains("cancelled by user") {
                        return Err(e);
                    }
                    copy_failed_count += 1;
                    consecutive_failures += 1;
                    self.emit(OffloadEvent::Warning {
                        message: format!("Primary copy failed for {}: {}", file.rel_path, e),
                    });
                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                    let task_id: Option<String> = conn
                        .query_row(
                            "SELECT id FROM copy_tasks
                             WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                            rusqlite::params![
                                self.config.job_id,
                                file.abs_path.to_string_lossy().as_ref(),
                                dest_file.to_string_lossy().as_ref(),
                            ],
                            |row| row.get(0),
                        )
                        .ok();
                    if let Some(tid) = task_id {
                        checkpoint::update_task_failed(&conn, &tid, &e.to_string())?;
                    }
                }
            }

            if let Err(e) = self.validate_source_snapshot(file, "primary copy completion") {
                self.emit(OffloadEvent::Warning {
                    message: e.to_string(),
                });
                copy_failed_count += 1;
                consecutive_failures += 1;
            }

            completed_bytes += file.size;

            self.emit(OffloadEvent::FileCopyCompleted {
                rel_path: file.rel_path.clone(),
                file_size: file.size,
                hashes: copy_hashes.get(&file.rel_path).cloned().unwrap_or_default(),
                file_index: i,
                total_files,
            });

            self.emit(OffloadEvent::JobProgress {
                completed_files: i + 1,
                total_files,
                completed_bytes,
                total_bytes,
                phase: OffloadPhase::Copying,
                elapsed_secs: start.elapsed().as_secs_f64(),
                message: None,
            });

            // Early abort: if 3+ consecutive failures, destination likely disconnected
            if consecutive_failures >= 3 {
                self.emit(OffloadEvent::Warning {
                    message: "Primary destination appears unavailable (3+ consecutive failures). Aborting copy phase.".into(),
                });
                break;
            }

            // Check for pause/cancel after each file
            self.check_paused().await?;
        }

        Ok((copy_hashes, copy_failed_count))
    }

    /// Phase 3b (cascade mode): Copy from PRIMARY destination → all SECONDARY destinations.
    /// The source card is now free to be ejected.
    async fn cascade_from_primary(
        &self,
        files: &[SourceFile],
        start: &Instant,
        total_bytes: u64,
    ) -> Result<usize> {
        let primary_dest = &self.config.dest_paths[0];
        let secondary_dests = &self.config.dest_paths[1..];
        let total_files = files.len();
        let mut completed_bytes: u64 = 0;
        let mut cascade_failed_count: usize = 0;

        // Overwrite policy for cascade: secondary destinations will be
        // verified in Phase 4 via verify_single_dest, so SkipIfVerified
        // is redundant and the primary SSD read is fast anyway.
        let copy_config = CopyEngineConfig {
            buffer_size: self.config.buffer_size,
            max_retries: self.config.max_retries,
            cascading_enabled: true,
            hash_algorithms: self.config.hash_algorithms.clone(),
            conflict_policy: copy_engine::FileConflictPolicy::Overwrite,
        };

        for (i, file) in files.iter().enumerate() {
            // Look up primary task status and actual path from DB
            let (primary_file, primary_status) = {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                let row: Option<(String, String)> = conn
                    .query_row(
                        "SELECT dest_path, status FROM copy_tasks
                         WHERE job_id = ?1 AND source_path = ?2
                         AND dest_path LIKE ?3
                         LIMIT 1",
                        rusqlite::params![
                            self.config.job_id,
                            file.abs_path.to_string_lossy().as_ref(),
                            format!(
                                "{}{}%",
                                primary_dest.to_string_lossy(),
                                std::path::MAIN_SEPARATOR
                            ),
                        ],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .ok();
                match row {
                    Some((path, status)) => (PathBuf::from(path), status),
                    None => (primary_dest.join(&file.rel_path), String::new()),
                }
            };

            // If primary was skipped (user-Skip) or failed, skip cascade —
            // don't cascade from an old file that wasn't freshly copied.
            // Mark ALL secondary tasks for this file as skipped so they don't
            // linger as 'pending' and cause false verify failures.
            if primary_status == "skipped" || primary_status == "failed" || !primary_file.exists() {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                for d in secondary_dests {
                    let dest = d.join(&file.rel_path);
                    let task_id: Option<String> = conn
                        .query_row(
                            "SELECT id FROM copy_tasks
                             WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3
                             AND status = 'pending'",
                            rusqlite::params![
                                self.config.job_id,
                                file.abs_path.to_string_lossy().as_ref(),
                                dest.to_string_lossy().as_ref(),
                            ],
                            |row| row.get(0),
                        )
                        .ok();
                    if let Some(tid) = task_id {
                        checkpoint::update_task_skipped(
                            &conn,
                            &tid,
                            &checkpoint::TaskHashes::default(),
                        )?;
                    }
                }
                completed_bytes += file.size;
                continue;
            }

            // Apply conflict resolutions for secondary destinations
            let mut secondary_files: Vec<PathBuf> = Vec::new();
            for d in secondary_dests {
                let raw_dest = d.join(&file.rel_path);
                let key = format!("{}::{}", file.rel_path, raw_dest.to_string_lossy());
                match self.config.conflict_resolutions.get(&key) {
                    Some(ConflictAction::Skip) => {
                        self.emit(OffloadEvent::FileSkipped {
                            rel_path: file.rel_path.clone(),
                            reason: format!(
                                "skipped by user ({})",
                                d.file_name().unwrap_or_default().to_string_lossy()
                            ),
                        });
                        // Mark task as skipped (not completed — file was not copied)
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        let task_id: Option<String> = conn
                            .query_row(
                                "SELECT id FROM copy_tasks
                                 WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                                rusqlite::params![
                                    self.config.job_id,
                                    file.abs_path.to_string_lossy().as_ref(),
                                    raw_dest.to_string_lossy().as_ref(),
                                ],
                                |row| row.get(0),
                            )
                            .ok();
                        if let Some(tid) = task_id {
                            checkpoint::update_task_skipped(
                                &conn,
                                &tid,
                                &checkpoint::TaskHashes::default(),
                            )?;
                        }
                        continue;
                    }
                    Some(ConflictAction::KeepBoth) => {
                        let renamed = generate_keep_both_path(&raw_dest);
                        {
                            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                            conn.execute(
                                "UPDATE copy_tasks SET dest_path = ?1, updated_at = datetime('now')
                                 WHERE job_id = ?2 AND source_path = ?3 AND dest_path = ?4",
                                rusqlite::params![
                                    renamed.to_string_lossy().as_ref(),
                                    self.config.job_id,
                                    file.abs_path.to_string_lossy().as_ref(),
                                    raw_dest.to_string_lossy().as_ref(),
                                ],
                            )?;
                        }
                        secondary_files.push(renamed);
                    }
                    Some(ConflictAction::Overwrite) => {
                        // Delete existing file so copy_file_multi won't skip it
                        // via SkipIfVerified policy.
                        if raw_dest.exists() {
                            let _ = std::fs::remove_file(&raw_dest);
                        }
                        secondary_files.push(raw_dest);
                    }
                    None => {
                        secondary_files.push(raw_dest);
                    }
                }
            }

            if secondary_files.is_empty() {
                completed_bytes += file.size;
                continue;
            }

            self.emit(OffloadEvent::FileCopyStarted {
                rel_path: file.rel_path.clone(),
                file_size: file.size,
                dest_count: secondary_files.len(),
            });

            // Mark secondary tasks as copying
            {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                for dest in &secondary_files {
                    conn.execute(
                        "UPDATE copy_tasks SET status = ?1, updated_at = datetime('now')
                         WHERE job_id = ?2 AND source_path = ?3 AND dest_path = ?4",
                        rusqlite::params![
                            STATUS_COPYING,
                            self.config.job_id,
                            file.abs_path.to_string_lossy().as_ref(),
                            dest.to_string_lossy().as_ref(),
                        ],
                    )?;
                }
            }

            let control = copy_engine::CopyControl {
                cancel_flag: Some(self.cancel.as_atomic()),
                pause_flag: Some(self.pause.as_atomic()),
                on_progress: None, // cascade doesn't need intra-file progress
            };

            // Read from primary copy → write to all secondary destinations
            match copy_engine::copy_file_multi(
                &primary_file,
                &secondary_files,
                &copy_config,
                &control,
            )
            .await
            {
                Ok(results) => {
                    // Count cascade failures
                    let file_failures = results.iter().filter(|r| !r.skipped && !r.success).count();
                    cascade_failed_count += file_failures;
                    for r in results.iter().filter(|r| !r.skipped && !r.success) {
                        self.emit(OffloadEvent::Warning {
                            message: format!(
                                "Cascade failed for {}: {}",
                                file.rel_path,
                                r.error.as_deref().unwrap_or("Unknown error")
                            ),
                        });
                    }

                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                    for r in &results {
                        let hashes = extract_task_hashes(&r.hash_results);

                        let task_id: Option<String> = conn
                            .query_row(
                                "SELECT id FROM copy_tasks
                                 WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                                rusqlite::params![
                                    self.config.job_id,
                                    file.abs_path.to_string_lossy().as_ref(),
                                    r.dest_path.to_string_lossy().as_ref(),
                                ],
                                |row| row.get(0),
                            )
                            .ok();

                        if let Some(tid) = task_id {
                            if r.success || r.skipped {
                                checkpoint::update_task_completed(&conn, &tid, &hashes)?;
                            } else {
                                checkpoint::update_task_failed(
                                    &conn,
                                    &tid,
                                    r.error.as_deref().unwrap_or("Cascade copy error"),
                                )?;
                            }
                        }
                    }
                }
                Err(e) => {
                    // Check if cancelled — propagate immediately
                    let err_str = e.to_string();
                    if err_str.contains("cancelled by user") {
                        return Err(e);
                    }
                    cascade_failed_count += secondary_files.len();
                    self.emit(OffloadEvent::Warning {
                        message: format!("Cascade failed for {}: {}", file.rel_path, e),
                    });
                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                    for dest in &secondary_files {
                        let task_id: Option<String> = conn
                            .query_row(
                                "SELECT id FROM copy_tasks
                                 WHERE job_id = ?1 AND source_path = ?2 AND dest_path = ?3",
                                rusqlite::params![
                                    self.config.job_id,
                                    file.abs_path.to_string_lossy().as_ref(),
                                    dest.to_string_lossy().as_ref(),
                                ],
                                |row| row.get(0),
                            )
                            .ok();
                        if let Some(tid) = task_id {
                            checkpoint::update_task_failed(&conn, &tid, &e.to_string())?;
                        }
                    }
                }
            }

            completed_bytes += file.size;

            self.emit(OffloadEvent::FileCopyCompleted {
                rel_path: file.rel_path.clone(),
                file_size: file.size,
                hashes: Vec::new(), // Cascade hashes already validated
                file_index: i,
                total_files,
            });

            self.emit(OffloadEvent::JobProgress {
                completed_files: i + 1,
                total_files,
                completed_bytes,
                total_bytes,
                phase: OffloadPhase::Cascading,
                elapsed_secs: start.elapsed().as_secs_f64(),
                message: None,
            });

            // Check for pause/cancel after each file
            self.check_paused().await?;
        }

        Ok(cascade_failed_count)
    }

    // ── Internal: Verify ─────────────────────────────────────────────

    async fn hash_file_stable_for_verify(
        &self,
        path: &Path,
        cfg: &HashEngineConfig,
        control: &hash_engine::HashControl<'_>,
    ) -> Result<Vec<HashResult>> {
        let before = FileSnapshot::read(path)?;
        let hashes = hash_engine::hash_file_with_control(path, cfg, control).await?;
        let after = FileSnapshot::read(path)?;
        if let Some(detail) = before.mismatch_detail(&after) {
            bail!("File changed during verification: {}", detail);
        }
        Ok(hashes)
    }

    /// Verify files on a single destination. Returns the number of failures.
    async fn verify_single_dest(
        &self,
        files: &[SourceFile],
        source_hashes: &HashMap<String, Vec<HashResult>>,
        dest_root: &Path,
        workflow_start: &Instant,
    ) -> Result<usize> {
        let cfg = HashEngineConfig {
            algorithms: self.config.hash_algorithms.clone(),
            buffer_size: self.config.buffer_size,
        };
        let mut failed = 0;
        let total_files = files.len();
        let total_bytes: u64 = files.iter().map(|f| f.size).sum();
        let mut completed_bytes: u64 = 0;

        for (fi, file) in files.iter().enumerate() {
            self.check_paused().await?;

            let fallback_hashes;
            let expected = match source_hashes.get(&file.rel_path) {
                Some(h) => h,
                None => {
                    // Prefer persisted copy hashes on resume; fall back to source hashing.
                    if let Some(h) = self.load_hash_from_db(file)? {
                        fallback_hashes = h;
                        &fallback_hashes
                    } else if file.abs_path.exists() {
                        let hash_control = hash_engine::HashControl {
                            cancel_flag: Some(self.cancel.as_atomic()),
                            pause_flag: Some(self.pause.as_atomic()),
                            on_progress: None,
                        };
                        match hash_engine::hash_file_with_control(
                            &file.abs_path,
                            &cfg,
                            &hash_control,
                        )
                        .await
                        {
                            Ok(hashes) => {
                                fallback_hashes = hashes;
                                &fallback_hashes
                            }
                            Err(e) => {
                                if e.to_string().contains("cancelled by user") {
                                    return Err(e);
                                }
                                failed += 1;
                                log::warn!("Cannot hash source {}: {}", file.rel_path, e);
                                continue;
                            }
                        }
                    } else {
                        failed += 1;
                        let msg =
                            format!("No hash available for {} (source ejected)", file.rel_path);
                        self.mark_tasks_failed_for_source(file, &msg)?;
                        log::warn!("{}", msg);
                        continue;
                    }
                }
            };

            // Look up task status from DB
            let (dest_file, task_id, task_status) = {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                let row: Option<(String, String, String)> = conn
                    .query_row(
                        "SELECT dest_path, id, status FROM copy_tasks
                         WHERE job_id = ?1 AND source_path = ?2
                         AND dest_path LIKE ?3
                         LIMIT 1",
                        rusqlite::params![
                            self.config.job_id,
                            file.abs_path.to_string_lossy().as_ref(),
                            format!(
                                "{}{}%",
                                dest_root.to_string_lossy(),
                                std::path::MAIN_SEPARATOR
                            ),
                        ],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .ok();
                match row {
                    Some((path, id, status)) => (PathBuf::from(path), Some(id), status),
                    None => (dest_root.join(&file.rel_path), None, String::new()),
                }
            };

            if task_status == "skipped" {
                completed_bytes += file.size;
                continue;
            }

            if !dest_file.exists() {
                failed += 1;
                {
                    if let Some(tid) = task_id {
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        checkpoint::update_task_failed(
                            &conn,
                            tid.as_str(),
                            "Verify failed: file not found after copy",
                        )?;
                    }
                }
                self.emit(OffloadEvent::FileVerified {
                    rel_path: file.rel_path.clone(),
                    dest_path: dest_file.to_string_lossy().into(),
                    verified: false,
                    mismatch_detail: Some("File not found after copy".into()),
                });
                completed_bytes += file.size;
                continue;
            }

            // Hash the destination file with intra-file progress so UI doesn't appear stuck
            let event_tx_verify = self.event_tx.clone();
            let base_completed_verify = completed_bytes;
            let workflow_start_clone = *workflow_start;
            let total_files_verify = total_files;
            let fi_verify = fi;
            let total_bytes_verify = total_bytes;
            let rel_path_verify = file.rel_path.clone();
            let last_verify_emit = std::sync::Mutex::new(Instant::now() - PROGRESS_EMIT_INTERVAL);
            let verify_progress_cb = move |bytes_hashed: u64, _file_total: u64| {
                let mut last = last_verify_emit.lock().unwrap_or_else(|e| e.into_inner());
                if last.elapsed() >= PROGRESS_EMIT_INTERVAL {
                    event_tx_verify
                        .send(OffloadEvent::JobProgress {
                            completed_files: fi_verify,
                            total_files: total_files_verify,
                            completed_bytes: base_completed_verify + bytes_hashed,
                            total_bytes: total_bytes_verify,
                            phase: OffloadPhase::Verifying,
                            elapsed_secs: workflow_start_clone.elapsed().as_secs_f64(),
                            message: Some(format!(
                                "Verifying ({}/{}) {}...",
                                fi_verify + 1,
                                total_files_verify,
                                rel_path_verify
                            )),
                        })
                        .ok();
                    *last = Instant::now();
                }
            };
            if let Some(tid) = &task_id {
                let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                checkpoint::update_task_status(&conn, tid, checkpoint::STATUS_VERIFYING)?;
            }
            let hash_control = hash_engine::HashControl {
                cancel_flag: Some(self.cancel.as_atomic()),
                pause_flag: Some(self.pause.as_atomic()),
                on_progress: Some(&verify_progress_cb),
            };
            match self
                .hash_file_stable_for_verify(&dest_file, &cfg, &hash_control)
                .await
            {
                Ok(actual) => {
                    let mut ok = true;
                    let mut detail = String::new();
                    for exp in expected {
                        if let Some(act) = actual.iter().find(|a| a.algorithm == exp.algorithm) {
                            if act.hex_digest != exp.hex_digest {
                                ok = false;
                                detail = format!(
                                    "{}: expected {} got {}",
                                    exp.algorithm, exp.hex_digest, act.hex_digest
                                );
                                break;
                            }
                        }
                    }

                    if !ok {
                        failed += 1;
                        // Mark task as failed in DB
                        if let Some(tid) = &task_id {
                            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                            checkpoint::update_task_failed(
                                &conn,
                                tid,
                                &format!("Verify mismatch: {}", detail),
                            )?;
                        }
                    } else if let Some(tid) = &task_id {
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        checkpoint::update_task_status(&conn, tid, checkpoint::STATUS_COMPLETED)?;
                    }

                    self.emit(OffloadEvent::FileVerified {
                        rel_path: file.rel_path.clone(),
                        dest_path: dest_file.to_string_lossy().into(),
                        verified: ok,
                        mismatch_detail: if ok { None } else { Some(detail) },
                    });
                }
                Err(e) => {
                    let err_msg = e.to_string();
                    if err_msg.contains("cancelled by user") {
                        return Err(e);
                    }
                    failed += 1;
                    if let Some(tid) = &task_id {
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        checkpoint::update_task_failed(&conn, tid, &format!("Hash error: {}", e))?;
                    }
                    self.emit(OffloadEvent::FileVerified {
                        rel_path: file.rel_path.clone(),
                        dest_path: dest_file.to_string_lossy().into(),
                        verified: false,
                        mismatch_detail: Some(format!("Hash error: {}", e)),
                    });
                }
            }

            completed_bytes += file.size;
            self.emit(OffloadEvent::JobProgress {
                completed_files: fi + 1,
                total_files,
                completed_bytes,
                total_bytes,
                phase: OffloadPhase::Verifying,
                elapsed_secs: workflow_start.elapsed().as_secs_f64(),
                message: Some(format!(
                    "Verifying ({}/{}) {}...",
                    fi + 1,
                    total_files,
                    file.rel_path
                )),
            });
        }

        Ok(failed)
    }

    fn mark_tasks_failed_for_source(&self, file: &SourceFile, reason: &str) -> Result<()> {
        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
        let mut stmt = conn.prepare(
            "SELECT id FROM copy_tasks
             WHERE job_id = ?1 AND source_path = ?2 AND status != 'skipped'",
        )?;
        let task_ids: Vec<String> = stmt
            .query_map(
                rusqlite::params![self.config.job_id, file.abs_path.to_string_lossy().as_ref()],
                |row| row.get(0),
            )?
            .filter_map(|row| row.ok())
            .collect();

        for task_id in task_ids {
            checkpoint::update_task_failed(&conn, &task_id, reason)?;
        }

        Ok(())
    }

    /// Load hash from DB for a file (used when source is no longer available).
    #[allow(clippy::type_complexity)]
    fn load_hash_from_db(&self, file: &SourceFile) -> Result<Option<Vec<HashResult>>> {
        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
        let row: Option<(
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )> = conn
            .query_row(
                "SELECT hash_xxh64, hash_sha256, hash_md5, hash_xxh128, hash_xxh3
                 FROM copy_tasks
                 WHERE job_id = ?1 AND source_path = ?2
                 AND (hash_xxh64 IS NOT NULL OR hash_sha256 IS NOT NULL
                      OR hash_md5 IS NOT NULL OR hash_xxh128 IS NOT NULL
                      OR hash_xxh3 IS NOT NULL)
                 LIMIT 1",
                rusqlite::params![self.config.job_id, file.abs_path.to_string_lossy().as_ref(),],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .ok();
        if let Some((xxh64, sha256, md5, xxh128, xxh3)) = row {
            let mut h = Vec::new();
            if let Some(v) = xxh64 {
                h.push(HashResult {
                    algorithm: HashAlgorithm::XXH64,
                    hex_digest: v,
                });
            }
            if let Some(v) = sha256 {
                h.push(HashResult {
                    algorithm: HashAlgorithm::SHA256,
                    hex_digest: v,
                });
            }
            if let Some(v) = md5 {
                h.push(HashResult {
                    algorithm: HashAlgorithm::MD5,
                    hex_digest: v,
                });
            }
            if let Some(v) = xxh128 {
                h.push(HashResult {
                    algorithm: HashAlgorithm::XXH128,
                    hex_digest: v,
                });
            }
            if let Some(v) = xxh3 {
                h.push(HashResult {
                    algorithm: HashAlgorithm::XXH3,
                    hex_digest: v,
                });
            }
            if h.is_empty() {
                Ok(None)
            } else {
                Ok(Some(h))
            }
        } else {
            Ok(None)
        }
    }

    /// Prepare retry files for a specific destination (used in cascade primary verify).
    fn prepare_retry_files_for_dest(
        &self,
        files: &[SourceFile],
        dest_root: &Path,
    ) -> Result<Vec<SourceFile>> {
        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
        let mut retry_files = Vec::new();
        for file in files {
            let is_failed: bool = conn
                .query_row(
                    "SELECT COUNT(*) FROM copy_tasks
                     WHERE job_id = ?1 AND source_path = ?2
                     AND dest_path LIKE ?3 AND status = 'failed'",
                    rusqlite::params![
                        self.config.job_id,
                        file.abs_path.to_string_lossy().as_ref(),
                        format!(
                            "{}{}%",
                            dest_root.to_string_lossy(),
                            std::path::MAIN_SEPARATOR
                        ),
                    ],
                    |row| row.get::<_, i64>(0),
                )
                .map(|c| c > 0)
                .unwrap_or(false);
            if is_failed {
                // Reset task status to pending for retry
                conn.execute(
                    "UPDATE copy_tasks SET status = 'pending', error_msg = NULL,
                     updated_at = datetime('now')
                     WHERE job_id = ?1 AND source_path = ?2
                     AND dest_path LIKE ?3 AND status = 'failed'",
                    rusqlite::params![
                        self.config.job_id,
                        file.abs_path.to_string_lossy().as_ref(),
                        format!(
                            "{}{}%",
                            dest_root.to_string_lossy(),
                            std::path::MAIN_SEPARATOR
                        ),
                    ],
                )?;
                retry_files.push(file.clone());
            }
        }
        Ok(retry_files)
    }

    /// Re-read destination files and compare hashes against source.
    async fn verify_destinations(
        &self,
        files: &[SourceFile],
        source_hashes: &HashMap<String, Vec<HashResult>>,
        errors: &mut Vec<String>,
        workflow_start: &Instant,
    ) -> Result<usize> {
        let cfg = HashEngineConfig {
            algorithms: self.config.hash_algorithms.clone(),
            buffer_size: self.config.buffer_size,
        };
        let mut failed = 0;
        let total_files = files.len();
        let total_bytes: u64 = files.iter().map(|f| f.size).sum();
        let dest_count = self.config.dest_paths.len() as u64;
        let effective_verify_total = total_bytes * dest_count.max(1);
        let total_verify_ops = total_files * self.config.dest_paths.len();
        let mut completed_ops: usize = 0;
        let mut completed_bytes: u64 = 0;

        for (fi, file) in files.iter().enumerate() {
            // Check pause/cancel between files
            self.check_paused().await?;

            let fallback_hashes;
            let expected = match source_hashes.get(&file.rel_path) {
                Some(h) => h,
                None => {
                    // Source hash missing in this process. Prefer persisted copy hashes
                    // on resume, then fall back to hashing the source if still present.
                    if let Some(hashes) = self.load_hash_from_db(file)? {
                        fallback_hashes = hashes;
                        &fallback_hashes
                    } else if file.abs_path.exists() {
                        self.emit(OffloadEvent::Warning {
                            message: format!(
                                "No cached hash for {}, computing from source...",
                                file.rel_path
                            ),
                        });
                        let hash_control = hash_engine::HashControl {
                            cancel_flag: Some(self.cancel.as_atomic()),
                            pause_flag: Some(self.pause.as_atomic()),
                            on_progress: None,
                        };
                        match hash_engine::hash_file_with_control(
                            &file.abs_path,
                            &cfg,
                            &hash_control,
                        )
                        .await
                        {
                            Ok(hashes) => {
                                fallback_hashes = hashes;
                                &fallback_hashes
                            }
                            Err(e) => {
                                if e.to_string().contains("cancelled by user") {
                                    return Err(e);
                                }
                                failed += self.config.dest_paths.len(); // all dests fail for this file
                                errors.push(format!("Cannot hash source {}: {}", file.rel_path, e));
                                continue;
                            }
                        }
                    } else {
                        failed += self.config.dest_paths.len();
                        let msg = format!(
                            "No hash available for {} (source ejected, no DB hash)",
                            file.rel_path
                        );
                        self.mark_tasks_failed_for_source(file, &msg)?;
                        errors.push(msg);
                        continue;
                    }
                }
            };

            for dest_root in &self.config.dest_paths {
                self.check_cancelled()?;

                // Look up task status and actual dest_path from DB.
                // Skipped tasks (user-Skip or SkipIfVerified) must NOT be verified:
                // user-Skip files are the OLD file (not a copy), verification would
                // mismatch → retry → delete → data loss.
                let (dest_file, task_id, task_status) = {
                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                    let row: Option<(String, String, String)> = conn
                        .query_row(
                            "SELECT dest_path, id, status FROM copy_tasks
                             WHERE job_id = ?1 AND source_path = ?2
                             AND dest_path LIKE ?3
                             LIMIT 1",
                            rusqlite::params![
                                self.config.job_id,
                                file.abs_path.to_string_lossy().as_ref(),
                                format!(
                                    "{}{}%",
                                    dest_root.to_string_lossy(),
                                    std::path::MAIN_SEPARATOR
                                ),
                            ],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                        )
                        .ok();
                    match row {
                        Some((path, id, status)) => (PathBuf::from(path), Some(id), status),
                        None => (dest_root.join(&file.rel_path), None, String::new()),
                    }
                };

                // Skip verification for tasks that were skipped
                if task_status == "skipped" {
                    completed_ops += 1;
                    completed_bytes += file.size;
                    continue;
                }

                let verify_msg = format!(
                    "Verifying ({}/{}) {}...",
                    completed_ops + 1,
                    total_verify_ops,
                    file.rel_path
                );

                if !dest_file.exists() {
                    failed += 1;
                    errors.push(format!("Missing: {:?}", dest_file));
                    // Mark task as failed in DB so retry can pick it up
                    // (skip if already marked failed by copy phase to avoid double-counting)
                    if let Some(tid) = &task_id {
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        if task_status != "failed" {
                            checkpoint::update_task_failed(
                                &conn,
                                tid,
                                "Verify failed: file not found after copy",
                            )?;
                        }
                    }
                    self.emit(OffloadEvent::FileVerified {
                        rel_path: file.rel_path.clone(),
                        dest_path: dest_file.to_string_lossy().into(),
                        verified: false,
                        mismatch_detail: Some("File not found after copy".into()),
                    });
                    completed_ops += 1;
                    continue;
                }

                // Progress callback for intra-file verify progress
                let event_tx = self.event_tx.clone();
                let base_completed_bytes = completed_bytes;
                let workflow_start_clone = *workflow_start;
                let total_files_for_progress = total_files;
                let fi_for_progress = fi;
                let progress_msg = verify_msg.clone();
                let progress_verify_total = effective_verify_total;
                let last_emit = std::sync::Mutex::new(Instant::now() - PROGRESS_EMIT_INTERVAL);
                let verify_progress = move |bytes_hashed: u64, _file_total: u64| {
                    let mut last = last_emit.lock().unwrap_or_else(|e| e.into_inner());
                    if last.elapsed() >= PROGRESS_EMIT_INTERVAL {
                        event_tx
                            .send(OffloadEvent::JobProgress {
                                completed_files: fi_for_progress,
                                total_files: total_files_for_progress,
                                completed_bytes: base_completed_bytes + bytes_hashed,
                                total_bytes: progress_verify_total,
                                phase: OffloadPhase::Verifying,
                                elapsed_secs: workflow_start_clone.elapsed().as_secs_f64(),
                                message: Some(progress_msg.clone()),
                            })
                            .ok();
                        *last = Instant::now();
                    }
                };

                if let Some(tid) = &task_id {
                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                    checkpoint::update_task_status(&conn, tid, checkpoint::STATUS_VERIFYING)?;
                }
                let hash_control = hash_engine::HashControl {
                    cancel_flag: Some(self.cancel.as_atomic()),
                    pause_flag: Some(self.pause.as_atomic()),
                    on_progress: Some(&verify_progress),
                };
                let actual = match self
                    .hash_file_stable_for_verify(&dest_file, &cfg, &hash_control)
                    .await
                {
                    Ok(hashes) => hashes,
                    Err(e) => {
                        if e.to_string().contains("cancelled by user") {
                            return Err(e);
                        }
                        failed += 1;
                        completed_ops += 1;
                        let err_detail = format!("Verify read failed: {}", e);
                        errors.push(format!("{}: {:?}", err_detail, dest_file));
                        if let Some(tid) = &task_id {
                            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                            checkpoint::update_task_failed(&conn, tid, &err_detail)?;
                        }
                        self.emit(OffloadEvent::FileVerified {
                            rel_path: file.rel_path.clone(),
                            dest_path: dest_file.to_string_lossy().into(),
                            verified: false,
                            mismatch_detail: Some(err_detail),
                        });
                        completed_bytes += file.size;
                        continue;
                    }
                };

                completed_ops += 1;

                let mut ok = true;
                let mut detail = None;

                for exp in expected {
                    if let Some(act) = actual.iter().find(|h| h.algorithm == exp.algorithm) {
                        if act.hex_digest != exp.hex_digest {
                            ok = false;
                            detail = Some(format!(
                                "{}: expected {} got {}",
                                exp.algorithm, exp.hex_digest, act.hex_digest
                            ));
                            break;
                        }
                    }
                }

                if !ok {
                    failed += 1;
                    let err_detail = detail.clone().unwrap_or_else(|| "Hash mismatch".into());
                    errors.push(format!(
                        "Hash mismatch: {} -> {:?}: {}",
                        file.rel_path, dest_file, err_detail
                    ));
                    // Mark task as failed in DB so retry can pick it up
                    // (skip if already marked failed to avoid double-counting)
                    if let Some(tid) = &task_id {
                        let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                        checkpoint::update_task_failed(
                            &conn,
                            tid,
                            &format!("Verify failed: {}", err_detail),
                        )?;
                    }
                } else if let Some(tid) = &task_id {
                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{}", e))?;
                    checkpoint::update_task_status(&conn, tid, checkpoint::STATUS_COMPLETED)?;
                }

                self.emit(OffloadEvent::FileVerified {
                    rel_path: file.rel_path.clone(),
                    dest_path: dest_file.to_string_lossy().into(),
                    verified: ok,
                    mismatch_detail: detail,
                });

                // Count each destination verification separately for accurate speed
                completed_bytes += file.size;
            }

            // Emit progress after each source file is fully verified across all dests
            self.emit(OffloadEvent::JobProgress {
                completed_files: fi + 1,
                total_files,
                completed_bytes,
                total_bytes: effective_verify_total,
                phase: OffloadPhase::Verifying,
                elapsed_secs: workflow_start.elapsed().as_secs_f64(),
                message: None,
            });
        }

        Ok(failed)
    }

    // ── Internal: MHL Seal ───────────────────────────────────────────

    /// Generate ASC MHL manifests for each destination.
    async fn run_transcoding(&self, files: &[SourceFile]) -> Result<()> {
        if !self.config.generate_proxies {
            return Ok(());
        }

        // Only transcode if we have at least one destination
        if self.config.dest_paths.is_empty() {
            return Ok(());
        }

        // Filter video files
        let video_files: Vec<&SourceFile> = files
            .iter()
            .filter(|f| crate::camera::metadata::is_video_file(&f.abs_path))
            .collect();

        if video_files.is_empty() {
            return Ok(());
        }

        self.emit(OffloadEvent::PhaseChanged {
            phase: OffloadPhase::Transcoding,
            message: format!(
                "Generating proxies for {} video files...",
                video_files.len()
            ),
            name: None,
        });

        // Use the primary destination for proxies
        let primary_dest = &self.config.dest_paths[0];
        let proxy_dir = primary_dest.join("Proxies");

        let total_video = video_files.len();
        for (idx, file) in video_files.iter().enumerate() {
            if self.cancel.is_cancelled() {
                break;
            }

            self.emit(OffloadEvent::ProxyTranscodeStarted {
                rel_path: file.rel_path.clone(),
                file_index: idx,
                total_files: total_video,
            });

            // Get timecode from DB if possible
            let timecode = {
                if let Ok(conn) = self.db.lock() {
                    conn.query_row(
                        "SELECT timecode_start FROM copy_tasks
                         WHERE job_id = ?1 AND source_path = ?2
                         AND timecode_start IS NOT NULL AND timecode_start != ''
                         LIMIT 1",
                        rusqlite::params![
                            self.config.job_id,
                            file.abs_path.to_string_lossy().as_ref()
                        ],
                        |row| row.get::<_, String>(0),
                    )
                    .ok()
                } else {
                    None
                }
            };

            // Use the file already copied to the primary destination as the source for transcoding
            // to avoid reading from the source card again.
            let source_on_primary = primary_dest.join(&file.rel_path);

            match crate::camera::transcode::generate_proxy(
                &source_on_primary,
                &proxy_dir,
                &self.config.proxy_config,
                timecode.as_deref().filter(|tc| !tc.is_empty()),
            ) {
                Ok(proxy_path) => {
                    let proxy_path_str = proxy_path.to_string_lossy().to_string();
                    // Update DB
                    if let Ok(conn) = self.db.lock() {
                        if let Err(e) = conn.execute(
                            "UPDATE copy_tasks SET proxy_path = ?1, updated_at = datetime('now')
                             WHERE job_id = ?2 AND source_path = ?3",
                            rusqlite::params![
                                proxy_path_str,
                                self.config.job_id,
                                file.abs_path.to_string_lossy().as_ref()
                            ],
                        ) {
                            log::warn!("Failed to persist proxy path for {}: {}", file.rel_path, e);
                        }
                    }
                    self.emit(OffloadEvent::ProxyTranscodeCompleted {
                        rel_path: file.rel_path.clone(),
                        proxy_path: proxy_path_str,
                        file_index: idx,
                        total_files: total_video,
                    });
                }
                Err(e) => {
                    log::error!("Proxy generation failed for {:?}: {}", file.rel_path, e);
                    self.emit(OffloadEvent::Warning {
                        message: format!("Proxy failed for {}: {}", file.rel_path, e),
                    });
                }
            }
        }

        Ok(())
    }

    async fn run_cloud_sync(&self, mhl_paths: &[PathBuf]) -> Result<()> {
        if !self.config.cloud_config.enabled {
            return Ok(());
        }

        self.emit(OffloadEvent::PhaseChanged {
            phase: OffloadPhase::CloudSync,
            message: "Initializing cloud synchronization...".into(),
            name: None,
        });

        let client = match crate::cloud_sync::CloudClient::new(&self.config.cloud_config.provider) {
            Ok(c) => c,
            Err(e) => {
                self.emit(OffloadEvent::Warning {
                    message: format!("Cloud sync failed to initialize: {}", e),
                });
                return Ok(());
            }
        };

        let remote_base = format!(
            "{}/{}",
            self.config.cloud_config.remote_path.trim_end_matches('/'),
            self.config.job_id
        );
        let mut upload_failures = 0usize;

        // 1. Upload MHL manifests
        for path in mhl_paths {
            if let Some(name) = path.file_name() {
                let remote_path = format!("{}/MHL/{}", remote_base, name.to_string_lossy());
                if let Err(e) = client.upload_file(path, &remote_path).await {
                    upload_failures += 1;
                    let message = format!("Cloud sync upload failed for {}: {}", path.display(), e);
                    log::warn!("{}", message);
                    self.emit(OffloadEvent::Warning { message });
                }
            }
        }

        // 2. Upload Thumbnails
        let thumbnails: Vec<String> = {
            if let Ok(conn) = self.db.lock() {
                let mut stmt = conn.prepare("SELECT DISTINCT thumbnail_path FROM copy_tasks WHERE job_id = ?1 AND thumbnail_path != ''")?;
                let rows =
                    stmt.query_map(rusqlite::params![self.config.job_id], |row| row.get(0))?;
                rows.flatten().collect()
            } else {
                Vec::new()
            }
        };

        for thumb_path_str in thumbnails {
            let path = Path::new(&thumb_path_str);
            if path.exists() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let remote_path = format!("{}/Thumbnails/{}", remote_base, name);
                if let Err(e) = client.upload_file(path, &remote_path).await {
                    upload_failures += 1;
                    let message = format!("Cloud sync upload failed for {}: {}", path.display(), e);
                    log::warn!("{}", message);
                    self.emit(OffloadEvent::Warning { message });
                }
            }
        }

        // 3. Optional: Upload Proxies
        if self.config.cloud_config.sync_proxies {
            let proxies: Vec<String> = {
                if let Ok(conn) = self.db.lock() {
                    let mut stmt = conn.prepare("SELECT DISTINCT proxy_path FROM copy_tasks WHERE job_id = ?1 AND proxy_path != ''")?;
                    let rows =
                        stmt.query_map(rusqlite::params![self.config.job_id], |row| row.get(0))?;
                    rows.flatten().collect()
                } else {
                    Vec::new()
                }
            };

            for proxy_path_str in proxies {
                let path = Path::new(&proxy_path_str);
                if path.exists() {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let remote_path = format!("{}/Proxies/{}", remote_base, name);
                    if let Err(e) = client.upload_file(path, &remote_path).await {
                        upload_failures += 1;
                        let message =
                            format!("Cloud sync upload failed for {}: {}", path.display(), e);
                        log::warn!("{}", message);
                        self.emit(OffloadEvent::Warning { message });
                    }
                }
            }
        }

        self.emit(OffloadEvent::PhaseChanged {
            phase: OffloadPhase::CloudSync,
            message: if upload_failures == 0 {
                "Cloud synchronization completed".into()
            } else {
                format!("Cloud synchronization completed with {upload_failures} failed upload(s)")
            },
            name: None,
        });

        Ok(())
    }

    async fn seal_mhl(
        &self,
        files: &[SourceFile],
        source_hashes: &HashMap<String, Vec<HashResult>>,
        errors: &mut Vec<String>,
    ) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        let tasks = {
            let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            checkpoint::get_all_tasks(&conn, &self.config.job_id)?
        };
        for root in &self.config.dest_paths {
            match self
                .seal_destination(root, files, source_hashes, &tasks)
                .await
            {
                Ok(Some(path)) => paths.push(path),
                Ok(None) => {}
                Err(cause) => {
                    let reason = format!("MHL sealing failed for {}: {cause:#}", root.display());
                    self.emit(OffloadEvent::Warning {
                        message: reason.clone(),
                    });
                    errors.push(reason.clone());
                    let conn = self.db.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
                    let error = crate::error::DitError::MhlWriteFailed {
                        path: root.display().to_string(),
                        source: cause,
                    };
                    if let Err(e) = crate::error_log::log_raw_error(
                        &conn,
                        error.code(),
                        &error.severity().to_string(),
                        &error.category().to_string(),
                        "workflow::seal_mhl",
                        &reason,
                        Some(&self.config.job_id),
                    ) {
                        log::warn!("Could not persist MHL error: {e}");
                    }
                }
            }
        }
        Ok(paths)
    }

    async fn seal_destination(
        &self,
        dest_root: &Path,
        files: &[SourceFile],
        source_hashes: &HashMap<String, Vec<HashResult>>,
        tasks: &[checkpoint::CheckpointRecord],
    ) -> Result<Option<PathBuf>> {
        let mut file_hashes = HashMap::new();
        let mut file_metadata = HashMap::new();
        let mut destination_tasks = HashMap::new();
        for task in tasks {
            let source = Path::new(&task.source_path);
            let relative = source.strip_prefix(&self.config.source_path)?;
            let dest_file = Path::new(&task.dest_path);
            // Keep Both may rename the file, while preserving its parent.
            if dest_file.parent() == dest_root.join(relative).parent() {
                destination_tasks.insert(source, task);
            }
        }
        for file in files {
            let task = destination_tasks
                .get(file.abs_path.as_path())
                .with_context(|| format!("Missing copy record for {}", file.rel_path))?;
            let dest_file = Path::new(&task.dest_path);
            let task_status = &task.status;
            // Skip MHL entry for tasks that were skipped (not copied this run)
            if task_status == "skipped" {
                continue;
            }
            anyhow::ensure!(
                task_status == checkpoint::STATUS_COMPLETED,
                "Cannot seal {} with copy status {}",
                file.rel_path,
                task_status
            );

            let hashes = source_hashes
                .get(&file.rel_path)
                .filter(|hashes| !hashes.is_empty())
                .with_context(|| format!("Missing MHL hashes for {}", file.rel_path))?;
            let manifest_path = dest_file
                .strip_prefix(dest_root)?
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            file_hashes.insert(manifest_path.clone(), hashes.clone());

            let modified = tokio::fs::metadata(dest_file)
                .await
                .with_context(|| format!("Cannot read MHL metadata for {}", dest_file.display()))?
                .modified()
                .ok()
                .map(chrono::DateTime::<chrono::Utc>::from)
                .unwrap_or_else(chrono::Utc::now);

            file_metadata.insert(manifest_path, (file.size, modified));
        }

        // A generation records the files copied in this operation. If every
        // task at this destination was skipped there is no new generation.
        if file_hashes.is_empty() {
            return Ok(None);
        }
        let mut history = mhl::load_or_create_history(dest_root).await?;
        mhl::create_generation(
            &mut history,
            &file_hashes,
            &file_metadata,
            MhlProcessType::Transfer,
            &MhlConfig::default(),
        )
        .await
        .map(Some)
    }

    fn emit_completion(&self, result: &OffloadResult) {
        // A delivery failure (for example an unwritable MHL) can leave every
        // media copy intact. Do not send a zero-failed-files success event.
        if !result.success && result.failed_files == 0 {
            let message = if result.errors.is_empty() {
                "Offload has unfinished tasks".to_string()
            } else {
                result.errors.join("\n")
            };
            self.emit(OffloadEvent::Error { message });
        } else {
            self.emit(OffloadEvent::Complete {
                total_files: result.total_files,
                total_bytes: result.total_bytes,
                duration_secs: result.duration_secs,
                mhl_paths: result
                    .mhl_paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                failed_files: result.failed_files,
            });
        }
    }
}

// ─── Helpers ─────────────────────────────────────────────────────────────

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    const TB: u64 = GB * 1024;

    if bytes >= TB {
        format!("{:.1} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::Path;

    #[test]
    fn checkpoint_setup_commits_entire_card() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("card");
        std::fs::create_dir(&source).unwrap();
        let db_path = tmp.path().join("jobs.sqlite");
        let db = Arc::new(std::sync::Mutex::new(
            crate::db::init_database(db_path.to_str().unwrap()).unwrap(),
        ));
        let files = (0..1000)
            .map(|index| {
                let name = format!("clip-{index}.bin");
                SourceFile {
                    abs_path: source.join(&name),
                    rel_path: name,
                    size: 1024,
                    snapshot: None,
                }
            })
            .collect::<Vec<_>>();
        for id in ["first", "second", "third", "interrupted"] {
            let (tx, _rx) = mpsc::unbounded_channel();
            let config = OffloadConfig {
                job_id: id.into(),
                source_path: source.clone(),
                dest_paths: vec![tmp.path().join("A"), tmp.path().join("B")],
                ..Default::default()
            };
            let workflow = OffloadWorkflow::new(config, db.clone(), tx);
            if id == "interrupted" {
                db.lock()
                    .unwrap()
                    .execute_batch(
                        "CREATE TRIGGER stop_insert BEFORE INSERT ON copy_tasks
                     WHEN NEW.source_path LIKE '%clip-500.bin'
                     BEGIN SELECT RAISE(ABORT, 'injected write failure'); END;",
                    )
                    .unwrap();
            }
            let start = Instant::now();
            let result = workflow.create_db_records(&files);
            let conn = db.lock().unwrap();
            let tasks: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM copy_tasks WHERE job_id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .unwrap();
            if id == "interrupted" {
                assert!(result.is_err());
                assert_eq!(tasks, 0);
                assert!(checkpoint::get_job_config(&conn, id).is_err());
            } else {
                result.unwrap();
                println!(
                    "checkpoint setup, 1000 files x 2 destinations: {:?}",
                    start.elapsed()
                );
                assert_eq!(tasks, 2000);
            }
        }
    }

    /// Create an in-memory DB with the same schema as production.
    fn test_db() -> Arc<std::sync::Mutex<Connection>> {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY, name TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                source_path TEXT NOT NULL,
                config_json TEXT,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now'))
            );
            CREATE TABLE IF NOT EXISTS copy_tasks (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL REFERENCES jobs(id),
                source_path TEXT NOT NULL, dest_path TEXT NOT NULL,
                file_size INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'pending',
                hash_xxh64 TEXT, hash_sha256 TEXT,
                hash_md5 TEXT, hash_xxh128 TEXT, hash_xxh3 TEXT,
                error_msg TEXT, retry_count INTEGER NOT NULL DEFAULT 0,
                retry_note TEXT,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now'))
            );",
        )
        .unwrap();
        Arc::new(std::sync::Mutex::new(conn))
    }

    /// Helper: write test files in a temp source directory
    fn create_source_files(dir: &Path, files: &[(&str, &[u8])]) {
        for (name, content) in files {
            let path = dir.join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(content).unwrap();
        }
    }

    /// Collect all events from the receiver until it closes
    async fn drain_events(mut rx: mpsc::UnboundedReceiver<OffloadEvent>) -> Vec<OffloadEvent> {
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        events
    }

    #[tokio::test]
    async fn test_full_offload_pipeline() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let dest1 = tmp.path().join("dest1");
        let dest2 = tmp.path().join("dest2");
        std::fs::create_dir_all(&source).unwrap();

        create_source_files(
            &source,
            &[
                ("clip001.mov", b"video data clip 001"),
                ("clip002.mov", b"video data clip 002 longer"),
                ("audio/boom.wav", b"audio waveform data"),
            ],
        );

        let db = test_db();
        let (tx, rx) = mpsc::unbounded_channel();

        let config = OffloadConfig {
            job_id: "test-job-1".into(),
            job_name: "Day 1 Offload".into(),
            source_path: source.clone(),
            dest_paths: vec![dest1.clone(), dest2.clone()],
            hash_algorithms: vec![HashAlgorithm::XXH64, HashAlgorithm::SHA256],
            buffer_size: 1024,
            source_verify: true,
            post_verify: true,
            generate_mhl: true,
            max_retries: 3,
            cascade: false,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db.clone(), tx);
        let result = workflow.execute().await.unwrap();

        // Verify result
        assert!(result.success);
        assert_eq!(result.total_files, 3);
        assert_eq!(result.failed_files, 0);
        assert_eq!(result.source_hashes.len(), 3);
        assert!(!result.mhl_paths.is_empty());

        // Verify all files were copied correctly
        for name in &["clip001.mov", "clip002.mov", "audio/boom.wav"] {
            let src_data = std::fs::read(source.join(name)).unwrap();
            let d1_data = std::fs::read(dest1.join(name)).unwrap();
            let d2_data = std::fs::read(dest2.join(name)).unwrap();
            assert_eq!(src_data, d1_data, "dest1 mismatch for {}", name);
            assert_eq!(src_data, d2_data, "dest2 mismatch for {}", name);
        }

        // Verify MHL was generated
        assert!(dest1.join("ascmhl").exists());
        assert!(dest2.join("ascmhl").exists());

        // Verify DB records
        {
            let conn = db.lock().unwrap();
            let status: String = conn
                .query_row("SELECT status FROM jobs WHERE id = 'test-job-1'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(status, "completed");

            let completed: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM copy_tasks WHERE job_id = 'test-job-1' AND status = 'completed'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            // 3 files × 2 destinations = 6 tasks
            assert_eq!(completed, 6);
        }

        // Verify we got meaningful events
        drop(workflow);
        let events = drain_events(rx).await;
        let phase_changes: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, OffloadEvent::PhaseChanged { .. }))
            .collect();
        assert!(phase_changes.len() >= 5); // PreFlight, SourceVerify, Copy, Verify, Seal/Complete
    }

    #[tokio::test]
    async fn mhl_seal_failure_blocks_cloud_and_preserves_other_destinations() {
        for resume in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let source = tmp.path().join("card");
            let blocked = tmp.path().join("drive_1");
            let healthy = tmp.path().join("drive%2").join("");
            create_source_files(&source, &[("take.bin", b"camera original")]);
            create_source_files(&blocked, &[("ascmhl", b"occupied")]);
            let db = Arc::new(std::sync::Mutex::new(
                crate::db::init_database(tmp.path().join("jobs.sqlite").to_str().unwrap()).unwrap(),
            ));
            let mut config = OffloadConfig {
                job_id: "sealing-failure".into(),
                source_path: source,
                dest_paths: vec![blocked.clone(), healthy.clone()],
                ..Default::default()
            };
            if resume {
                let mut setup = config.clone();
                setup.generate_mhl = false;
                let (tx, _) = mpsc::unbounded_channel();
                let first = OffloadWorkflow::new(setup, db.clone(), tx)
                    .execute()
                    .await
                    .unwrap();
                assert!(first.success, "{:?}", first.errors);
                checkpoint::update_job_status(&db.lock().unwrap(), &config.job_id, "verifying")
                    .unwrap();
            }
            config.cloud_config.enabled = true;
            let (tx, rx) = mpsc::unbounded_channel();
            let wf = OffloadWorkflow::new(config, db.clone(), tx);
            let result = if resume {
                wf.execute_resume().await
            } else {
                wf.execute().await
            }
            .unwrap();
            assert!(!result.success);
            assert_eq!(result.failed_files, 0);
            assert_eq!(result.mhl_paths.len(), 1);
            assert!(result.mhl_paths[0].starts_with(&healthy));
            assert!(
                mhl::verifier::verify_mhl_path(&healthy, Default::default())
                    .unwrap()
                    .summary
                    .success
            );
            let reason = result
                .errors
                .iter()
                .find(|msg| msg.contains("drive_1") && msg.contains("ascmhl"))
                .unwrap();
            {
                let conn = db.lock().unwrap();
                let status: String = conn
                    .query_row(
                        "SELECT status FROM jobs WHERE id=?1",
                        [&result.job_id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(status, "completed_with_errors");
                let persisted: String = conn
                    .query_row(
                        "SELECT message FROM error_log WHERE job_id=?1 AND error_code='E1502'",
                        [&result.job_id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(persisted, *reason);
            }
            #[cfg(feature = "desktop")]
            assert!(
                matches!(crate::notify::NotifyEvent::from_offload_result(&result, "test"),
                crate::notify::NotifyEvent::OffloadFailed { error, .. } if error.contains(reason))
            );
            drop(wf);
            let events = drain_events(rx).await;
            assert!(events.iter().any(
                |ev| matches!(ev, OffloadEvent::Error { message } if message.contains(reason))
            ));
            assert!(!events.iter().any(|ev| matches!(
                ev,
                OffloadEvent::Complete { .. }
                    | OffloadEvent::PhaseChanged {
                        phase: OffloadPhase::CloudSync,
                        ..
                    }
            )));
        }
    }

    #[tokio::test]
    async fn mhl_seal_skips_destinations_with_no_copied_files() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("card");
        let dest = tmp.path().join("archive");
        create_source_files(&source, &[("take.bin", b"original")]);
        create_source_files(&dest, &[("take.bin", b"keep this")]);
        let config = OffloadConfig {
            job_id: "all-skipped".into(),
            source_path: source,
            dest_paths: vec![dest.clone()],
            conflict_resolutions: HashMap::from([(
                format!("take.bin::{}", dest.join("take.bin").display()),
                ConflictAction::Skip,
            )]),
            ..Default::default()
        };
        let (tx, _) = mpsc::unbounded_channel();
        let result = OffloadWorkflow::new(config, test_db(), tx)
            .execute()
            .await
            .unwrap();
        assert!(result.success, "{:?}", result.errors);
        assert!(result.mhl_paths.is_empty());
        assert!(!dest.join(mhl::ASCMHL_DIR_NAME).exists());
        assert_eq!(std::fs::read(dest.join("take.bin")).unwrap(), b"keep this");
    }

    #[tokio::test]
    async fn test_offload_without_source_verify() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();

        create_source_files(&source, &[("file.bin", b"binary content 12345")]);

        let db = test_db();
        let (tx, _rx) = mpsc::unbounded_channel();

        let config = OffloadConfig {
            job_id: "test-no-srcverify".into(),
            job_name: "Quick Copy".into(),
            source_path: source,
            dest_paths: vec![dest.clone()],
            hash_algorithms: vec![HashAlgorithm::XXH64],
            buffer_size: 1024,
            source_verify: false,
            post_verify: true,
            generate_mhl: false,
            max_retries: 1,
            cascade: false,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db, tx);
        let result = workflow.execute().await.unwrap();

        assert!(result.success);
        assert_eq!(result.total_files, 1);
        // Even without explicit source verify, inline copy hashes are used
        assert_eq!(result.source_hashes.len(), 1);
        assert_eq!(
            std::fs::read(dest.join("file.bin")).unwrap(),
            b"binary content 12345"
        );
    }

    #[tokio::test]
    async fn test_offload_post_verify_detects_corruption() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();

        create_source_files(&source, &[("data.raw", b"original raw camera data")]);

        let db = test_db();
        let (tx, _rx) = mpsc::unbounded_channel();

        let config = OffloadConfig {
            job_id: "test-corrupt".into(),
            job_name: "Corrupt Test".into(),
            source_path: source,
            dest_paths: vec![dest.clone()],
            hash_algorithms: vec![HashAlgorithm::SHA256],
            buffer_size: 1024,
            source_verify: true,
            post_verify: true,
            generate_mhl: false,
            max_retries: 1,
            cascade: false,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db, tx);
        let result = workflow.execute().await.unwrap();

        // Copy should succeed initially
        assert!(result.success);

        // Now corrupt the destination file and run verify again manually
        std::fs::write(dest.join("data.raw"), b"CORRUPTED!!!").unwrap();

        // Re-read and verify
        let cfg = HashEngineConfig {
            algorithms: vec![HashAlgorithm::SHA256],
            buffer_size: 1024,
        };
        let original_hash = &result.source_hashes["data.raw"];
        let corrupted_hash = hash_engine::hash_file(&dest.join("data.raw"), &cfg)
            .await
            .unwrap();

        assert_ne!(
            original_hash[0].hex_digest, corrupted_hash[0].hex_digest,
            "Corruption should produce different hash"
        );
    }

    #[tokio::test]
    async fn test_source_tree_validation_fails_when_scanned_path_disappears() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();
        create_source_files(
            &source,
            &[("clip.mov.renamed-during-source-hash", b"camera data")],
        );

        let db = test_db();
        let (tx, _rx) = mpsc::unbounded_channel();
        let config = OffloadConfig {
            job_id: "test-source-tree-drift".into(),
            job_name: "Source Drift".into(),
            source_path: source.clone(),
            dest_paths: vec![dest],
            hash_algorithms: vec![HashAlgorithm::XXH64],
            buffer_size: 1024,
            source_verify: true,
            post_verify: true,
            generate_mhl: false,
            max_retries: 1,
            cascade: false,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db.clone(), tx);
        let files = workflow.scan_source().await.unwrap();
        workflow.create_db_records(&files).unwrap();
        std::fs::rename(
            source.join("clip.mov.renamed-during-source-hash"),
            source.join("clip.mov"),
        )
        .unwrap();

        let err = workflow
            .validate_source_tree_snapshot(&files, "source verification")
            .await
            .unwrap_err();
        let err_msg = err.to_string();
        assert!(err_msg.contains("missing"));
        assert!(err_msg.contains("appeared"));

        let conn = db.lock().unwrap();
        let failed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM copy_tasks WHERE job_id = 'test-source-tree-drift' AND status = 'failed'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(failed, 1);
    }

    #[tokio::test]
    async fn test_final_destination_guard_marks_corruption_failed() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();
        create_source_files(&source, &[("data.raw", b"original raw camera data")]);

        let db = test_db();
        let (tx, _rx) = mpsc::unbounded_channel();
        let config = OffloadConfig {
            job_id: "test-final-guard".into(),
            job_name: "Final Guard".into(),
            source_path: source.clone(),
            dest_paths: vec![dest.clone()],
            hash_algorithms: vec![HashAlgorithm::SHA256],
            buffer_size: 1024,
            source_verify: true,
            post_verify: true,
            generate_mhl: false,
            max_retries: 1,
            cascade: false,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db.clone(), tx);
        let result = workflow.execute().await.unwrap();
        assert!(result.success);

        std::fs::write(dest.join("data.raw"), b"CORRUPTED!!!").unwrap();

        let source_files = workflow.scan_source().await.unwrap();
        let mut errors = Vec::new();
        let failures = workflow
            .run_final_destination_guard(
                &source_files,
                &result.source_hashes,
                &mut errors,
                &Instant::now(),
            )
            .await
            .unwrap();
        assert_eq!(failures, 1);
        assert_eq!(errors.len(), 1);

        let conn = db.lock().unwrap();
        let (status, error_msg): (String, Option<String>) = conn
            .query_row(
                "SELECT status, error_msg FROM copy_tasks WHERE job_id = 'test-final-guard'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, "failed");
        assert!(error_msg
            .as_deref()
            .unwrap_or_default()
            .contains("Verify failed"));
    }

    #[tokio::test]
    async fn test_offload_ignores_ds_store() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();

        create_source_files(
            &source,
            &[
                ("clip.mov", b"video"),
                (".DS_Store", b"mac junk"),
                ("Thumbs.db", b"windows junk"),
            ],
        );

        let db = test_db();
        let (tx, _rx) = mpsc::unbounded_channel();

        let config = OffloadConfig {
            job_id: "test-ignore".into(),
            job_name: "Ignore Test".into(),
            source_path: source,
            dest_paths: vec![dest.clone()],
            hash_algorithms: vec![HashAlgorithm::XXH64],
            buffer_size: 1024,
            source_verify: false,
            post_verify: false,
            generate_mhl: false,
            max_retries: 1,
            cascade: false,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db, tx);
        let result = workflow.execute().await.unwrap();

        assert!(result.success);
        // Only clip.mov should be copied (DS_Store and Thumbs.db ignored)
        assert_eq!(result.total_files, 1);
        assert!(dest.join("clip.mov").exists());
        assert!(!dest.join(".DS_Store").exists());
        assert!(!dest.join("Thumbs.db").exists());
    }

    #[tokio::test]
    async fn test_cleanup_removes_appledouble_sidecars_from_destinations() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        let ascmhl = dest.join("ascmhl");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&ascmhl).unwrap();
        std::fs::write(dest.join("normal.txt"), b"keep").unwrap();
        std::fs::write(dest.join("._normal.txt"), b"appledouble").unwrap();
        std::fs::write(ascmhl.join("0001_test.mhl"), b"keep mhl").unwrap();
        std::fs::write(ascmhl.join("._0001_test.mhl"), b"appledouble mhl").unwrap();

        let db = test_db();
        let (tx, _rx) = mpsc::unbounded_channel();
        let config = OffloadConfig {
            job_id: "test-appledouble-cleanup".into(),
            job_name: "AppleDouble Cleanup".into(),
            source_path: source,
            dest_paths: vec![dest.clone()],
            ..Default::default()
        };
        let workflow = OffloadWorkflow::new(config, db, tx);

        let removed = workflow.cleanup_appledouble_sidecars_in_destinations();
        assert_eq!(removed, 2);
        assert!(dest.join("normal.txt").exists());
        assert!(!dest.join("._normal.txt").exists());
        assert!(ascmhl.join("0001_test.mhl").exists());
        assert!(!ascmhl.join("._0001_test.mhl").exists());
    }

    #[tokio::test]
    async fn test_offload_empty_source_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("empty_src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();

        let db = test_db();
        let (tx, _rx) = mpsc::unbounded_channel();

        let config = OffloadConfig {
            job_id: "test-empty".into(),
            job_name: "Empty".into(),
            source_path: source,
            dest_paths: vec![dest],
            source_verify: false,
            post_verify: false,
            generate_mhl: false,
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db, tx);
        let err = workflow.execute().await.unwrap_err();
        assert!(err.to_string().contains("No files found"));
    }

    #[tokio::test]
    async fn test_offload_multi_dest_consistency() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let d1 = tmp.path().join("d1");
        let d2 = tmp.path().join("d2");
        let d3 = tmp.path().join("d3");
        std::fs::create_dir_all(&source).unwrap();

        create_source_files(
            &source,
            &[
                ("A001C001.mov", b"ARRI footage A001C001"),
                ("A001C002.mov", b"ARRI footage A001C002 take 2"),
            ],
        );

        let db = test_db();
        let (tx, _rx) = mpsc::unbounded_channel();

        let config = OffloadConfig {
            job_id: "test-3dest".into(),
            job_name: "Triple Backup".into(),
            source_path: source.clone(),
            dest_paths: vec![d1.clone(), d2.clone(), d3.clone()],
            hash_algorithms: vec![HashAlgorithm::XXH64, HashAlgorithm::SHA256],
            buffer_size: 1024,
            source_verify: true,
            post_verify: true,
            generate_mhl: false,
            max_retries: 1,
            cascade: false,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db.clone(), tx);
        let result = workflow.execute().await.unwrap();

        assert!(result.success);
        assert_eq!(result.total_files, 2);

        // All three destinations must match source exactly
        for name in &["A001C001.mov", "A001C002.mov"] {
            let src = std::fs::read(source.join(name)).unwrap();
            assert_eq!(src, std::fs::read(d1.join(name)).unwrap());
            assert_eq!(src, std::fs::read(d2.join(name)).unwrap());
            assert_eq!(src, std::fs::read(d3.join(name)).unwrap());
        }

        // 2 files × 3 dests = 6 tasks all completed
        let conn = db.lock().unwrap();
        let count: usize = conn
            .query_row(
                "SELECT COUNT(*) FROM copy_tasks WHERE job_id = 'test-3dest' AND status = 'completed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 6);
    }

    #[tokio::test]
    async fn test_cascading_copy_primary_then_secondary() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let primary = tmp.path().join("fast_ssd");
        let secondary1 = tmp.path().join("shuttle1");
        let secondary2 = tmp.path().join("shuttle2");
        std::fs::create_dir_all(&source).unwrap();

        create_source_files(
            &source,
            &[
                ("A001C001.braw", b"BMPCC footage clip 001 take 1"),
                ("A001C002.braw", b"BMPCC footage clip 002 take 1 longer"),
                ("audio/boom.wav", b"audio boom track day 1"),
            ],
        );

        let db = test_db();
        let (tx, rx) = mpsc::unbounded_channel();

        let config = OffloadConfig {
            job_id: "test-cascade".into(),
            job_name: "Cascade Day 1".into(),
            source_path: source.clone(),
            dest_paths: vec![primary.clone(), secondary1.clone(), secondary2.clone()],
            hash_algorithms: vec![HashAlgorithm::XXH64, HashAlgorithm::SHA256],
            buffer_size: 1024,
            source_verify: true,
            post_verify: true,
            generate_mhl: false,
            max_retries: 1,
            cascade: true,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db.clone(), tx);
        let result = workflow.execute().await.unwrap();

        assert!(result.success, "Cascade offload should succeed");
        assert_eq!(result.total_files, 3);
        assert_eq!(result.failed_files, 0);

        // ALL destinations must match source exactly
        for name in &["A001C001.braw", "A001C002.braw", "audio/boom.wav"] {
            let src_data = std::fs::read(source.join(name)).unwrap();
            let pri_data = std::fs::read(primary.join(name)).unwrap();
            let s1_data = std::fs::read(secondary1.join(name)).unwrap();
            let s2_data = std::fs::read(secondary2.join(name)).unwrap();
            assert_eq!(src_data, pri_data, "Primary mismatch for {}", name);
            assert_eq!(src_data, s1_data, "Secondary1 mismatch for {}", name);
            assert_eq!(src_data, s2_data, "Secondary2 mismatch for {}", name);
        }

        // 3 files × 3 dests = 9 tasks all completed
        {
            let conn = db.lock().unwrap();
            let count: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM copy_tasks WHERE job_id = 'test-cascade' AND status = 'completed'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 9);
        }

        // Verify we got Cascading phase events
        drop(workflow);
        let events = drain_events(rx).await;
        let cascading_events: Vec<_> = events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    OffloadEvent::PhaseChanged {
                        phase: OffloadPhase::Cascading,
                        ..
                    }
                )
            })
            .collect();
        assert!(
            !cascading_events.is_empty(),
            "Should have emitted a Cascading phase event"
        );
    }

    #[tokio::test]
    async fn test_cascade_single_dest_falls_back_to_normal() {
        // With only 1 dest, cascade should behave like normal mode
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();

        create_source_files(&source, &[("clip.mov", b"single dest cascade test")]);

        let db = test_db();
        let (tx, rx) = mpsc::unbounded_channel();

        let config = OffloadConfig {
            job_id: "test-cascade-single".into(),
            job_name: "Single Dest Cascade".into(),
            source_path: source.clone(),
            dest_paths: vec![dest.clone()],
            hash_algorithms: vec![HashAlgorithm::XXH64],
            buffer_size: 1024,
            source_verify: false,
            post_verify: false,
            generate_mhl: false,
            max_retries: 1,
            cascade: true, // enabled but only 1 dest → should not cascade
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db, tx);
        let result = workflow.execute().await.unwrap();

        assert!(result.success);
        assert_eq!(result.total_files, 1);
        assert_eq!(
            std::fs::read(dest.join("clip.mov")).unwrap(),
            b"single dest cascade test"
        );

        // Should NOT have Cascading phase (only 1 dest)
        drop(workflow);
        let events = drain_events(rx).await;
        let cascading_events: Vec<_> = events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    OffloadEvent::PhaseChanged {
                        phase: OffloadPhase::Cascading,
                        ..
                    }
                )
            })
            .collect();
        assert!(
            cascading_events.is_empty(),
            "Should NOT cascade when there's only 1 destination"
        );
    }

    #[tokio::test]
    async fn test_resume_after_source_verify_interruption_copies_pending_files() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();

        create_source_files(
            &source,
            &[
                ("clip001.mov", b"pre-copy hash interruption clip 001"),
                ("clip002.mov", b"pre-copy hash interruption clip 002"),
            ],
        );

        let db = test_db();
        let (setup_tx, _setup_rx) = mpsc::unbounded_channel();
        let setup_config = OffloadConfig {
            job_id: "test-resume-source-hash".into(),
            job_name: "Resume Source Hash".into(),
            source_path: source.clone(),
            dest_paths: vec![dest.clone()],
            hash_algorithms: vec![HashAlgorithm::XXH64, HashAlgorithm::SHA256],
            buffer_size: 1024,
            source_verify: true,
            post_verify: true,
            generate_mhl: false,
            max_retries: 1,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let setup_workflow = OffloadWorkflow::new(setup_config.clone(), db.clone(), setup_tx);
        let source_files = setup_workflow.scan_source().await.unwrap();
        setup_workflow.create_db_records(&source_files).unwrap();
        {
            let conn = db.lock().unwrap();
            checkpoint::update_job_status(&conn, &setup_config.job_id, "terminated").unwrap();
        }

        let (tx, rx) = mpsc::unbounded_channel();
        let resume_config = OffloadConfig {
            source_verify: false,
            post_verify: true,
            generate_mhl: false,
            ..setup_config
        };
        let resume_workflow = OffloadWorkflow::new(resume_config, db.clone(), tx);
        let result = resume_workflow.execute_resume().await.unwrap();

        assert!(result.success);
        assert_eq!(
            std::fs::read(dest.join("clip001.mov")).unwrap(),
            b"pre-copy hash interruption clip 001"
        );
        assert_eq!(
            std::fs::read(dest.join("clip002.mov")).unwrap(),
            b"pre-copy hash interruption clip 002"
        );

        {
            let conn = db.lock().unwrap();
            let completed: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM copy_tasks WHERE job_id = 'test-resume-source-hash' AND status = 'completed'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(completed, 2);
        }

        drop(resume_workflow);
        let events = drain_events(rx).await;
        assert!(
            events.iter().any(|e| matches!(
                e,
                OffloadEvent::PhaseChanged {
                    phase: OffloadPhase::Copying,
                    ..
                }
            )),
            "resume should copy pending files"
        );
        assert!(
            !events.iter().any(|e| matches!(
                e,
                OffloadEvent::PhaseChanged {
                    phase: OffloadPhase::SourceVerify,
                    ..
                }
            )),
            "resume should not restart the separate pre-copy source hash phase"
        );
    }

    #[tokio::test]
    async fn test_resume_skips_completed_tasks_and_copies_only_pending() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&dest).unwrap();

        create_source_files(
            &source,
            &[
                ("clip001.mov", b"source clip one"),
                ("clip002.mov", b"source clip two"),
            ],
        );
        std::fs::write(dest.join("clip001.mov"), b"already verified sentinel").unwrap();

        let db = test_db();
        let (setup_tx, _setup_rx) = mpsc::unbounded_channel();
        let setup_config = OffloadConfig {
            job_id: "test-resume-skips-completed".into(),
            job_name: "Resume Skip Completed".into(),
            source_path: source.clone(),
            dest_paths: vec![dest.clone()],
            hash_algorithms: vec![HashAlgorithm::SHA256],
            buffer_size: 1024,
            source_verify: false,
            post_verify: true,
            generate_mhl: false,
            max_retries: 1,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let setup_workflow = OffloadWorkflow::new(setup_config.clone(), db.clone(), setup_tx);
        let source_files = setup_workflow.scan_source().await.unwrap();
        setup_workflow.create_db_records(&source_files).unwrap();
        {
            let conn = db.lock().unwrap();
            let completed_task_id: String = conn
                .query_row(
                    "SELECT id FROM copy_tasks WHERE job_id = ?1 AND source_path = ?2",
                    rusqlite::params![
                        setup_config.job_id,
                        source.join("clip001.mov").to_string_lossy().as_ref()
                    ],
                    |row| row.get(0),
                )
                .unwrap();
            checkpoint::update_task_completed(
                &conn,
                &completed_task_id,
                &TaskHashes {
                    sha256: Some("stored-completed-hash".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            checkpoint::update_job_status(&conn, &setup_config.job_id, "terminated").unwrap();
        }

        let (tx, rx) = mpsc::unbounded_channel();
        let resume_config = OffloadConfig {
            source_verify: false,
            post_verify: true,
            generate_mhl: false,
            ..setup_config
        };
        let resume_workflow = OffloadWorkflow::new(resume_config, db.clone(), tx);
        let result = resume_workflow.execute_resume().await.unwrap();

        assert!(result.success);
        assert_eq!(
            std::fs::read(dest.join("clip001.mov")).unwrap(),
            b"already verified sentinel",
            "resume must not rewrite a task already marked completed"
        );
        assert_eq!(
            std::fs::read(dest.join("clip002.mov")).unwrap(),
            b"source clip two"
        );

        {
            let conn = db.lock().unwrap();
            let pending: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM copy_tasks WHERE job_id = 'test-resume-skips-completed' AND status = 'pending'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let completed: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM copy_tasks WHERE job_id = 'test-resume-skips-completed' AND status = 'completed'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(pending, 0);
            assert_eq!(completed, 2);
        }

        drop(resume_workflow);
        let events = drain_events(rx).await;
        assert!(
            !events.iter().any(|e| matches!(
                e,
                OffloadEvent::FileCopyStarted { rel_path, .. } if rel_path == "clip001.mov"
            )),
            "completed tasks should not re-enter copy"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                OffloadEvent::FileCopyStarted { rel_path, .. } if rel_path == "clip002.mov"
            )),
            "pending tasks should still be copied"
        );
    }

    #[tokio::test]
    async fn test_verify_only_resume_after_post_verify_interruption_without_source() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        std::fs::create_dir_all(&source).unwrap();

        create_source_files(
            &source,
            &[
                ("clip001.mov", b"verify-only resume clip 001"),
                ("clip002.mov", b"verify-only resume clip 002"),
            ],
        );

        let db = test_db();
        let (tx, _rx) = mpsc::unbounded_channel();
        let config = OffloadConfig {
            job_id: "test-verify-only-resume".into(),
            job_name: "Verify Only Resume".into(),
            source_path: source.clone(),
            dest_paths: vec![dest.clone()],
            hash_algorithms: vec![HashAlgorithm::XXH64, HashAlgorithm::SHA256],
            buffer_size: 1024,
            source_verify: false,
            post_verify: false,
            generate_mhl: false,
            max_retries: 1,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config.clone(), db.clone(), tx);
        let initial = workflow.execute().await.unwrap();
        assert!(initial.success);
        std::fs::remove_dir_all(&source).unwrap();

        {
            let conn = db.lock().unwrap();
            checkpoint::update_job_status(&conn, &config.job_id, "verifying").unwrap();
            conn.execute(
                "UPDATE copy_tasks SET status = 'verifying' WHERE job_id = ?1 AND source_path LIKE '%clip001.mov'",
                rusqlite::params![config.job_id],
            )
            .unwrap();
        }

        let (resume_tx, resume_rx) = mpsc::unbounded_channel();
        let resume_config = OffloadConfig {
            source_verify: false,
            post_verify: true,
            generate_mhl: false,
            ..config
        };
        let resume_workflow = OffloadWorkflow::new(resume_config, db.clone(), resume_tx);
        let result = resume_workflow.execute_resume().await.unwrap();

        assert!(result.success);
        assert_eq!(
            std::fs::read(dest.join("clip001.mov")).unwrap(),
            b"verify-only resume clip 001"
        );
        assert_eq!(
            std::fs::read(dest.join("clip002.mov")).unwrap(),
            b"verify-only resume clip 002"
        );

        {
            let conn = db.lock().unwrap();
            let completed: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM copy_tasks WHERE job_id = 'test-verify-only-resume' AND status = 'completed'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(completed, 2);
        }

        drop(resume_workflow);
        let events = drain_events(resume_rx).await;
        assert!(
            events.iter().any(|e| matches!(
                e,
                OffloadEvent::PhaseChanged {
                    phase: OffloadPhase::Verifying,
                    ..
                }
            )),
            "verify-only resume should re-enter destination verification"
        );
        assert!(
            !events.iter().any(|e| matches!(
                e,
                OffloadEvent::PhaseChanged {
                    phase: OffloadPhase::Copying,
                    ..
                }
            )),
            "verify-only resume should not require source-card copy work"
        );
    }

    #[tokio::test]
    async fn test_verify_only_resume_without_source_or_db_hash_fails_task() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("src");
        let dest = tmp.path().join("dst");
        let source_file = source.join("clip001.mov");
        let dest_file = dest.join("clip001.mov");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&dest_file, b"destination exists but no trusted hash").unwrap();

        let db = test_db();
        let job_id = "test-verify-no-hash".to_string();
        {
            let conn = db.lock().unwrap();
            checkpoint::create_job(
                &conn,
                &job_id,
                "Verify Missing Hash",
                source.to_string_lossy().as_ref(),
                None,
            )
            .unwrap();
            checkpoint::insert_task(
                &conn,
                "task-no-hash",
                &job_id,
                source_file.to_string_lossy().as_ref(),
                dest_file.to_string_lossy().as_ref(),
                dest_file.metadata().unwrap().len(),
            )
            .unwrap();
            checkpoint::update_task_status(&conn, "task-no-hash", checkpoint::STATUS_VERIFYING)
                .unwrap();
            checkpoint::update_job_status(&conn, &job_id, "verifying").unwrap();
        }

        let (tx, _rx) = mpsc::unbounded_channel();
        let config = OffloadConfig {
            job_id: job_id.clone(),
            job_name: "Verify Missing Hash".into(),
            source_path: source,
            dest_paths: vec![dest],
            hash_algorithms: vec![HashAlgorithm::XXH64, HashAlgorithm::SHA256],
            buffer_size: 1024,
            source_verify: false,
            post_verify: true,
            generate_mhl: false,
            max_retries: 1,
            conflict_resolutions: HashMap::new(),
            ..Default::default()
        };

        let workflow = OffloadWorkflow::new(config, db.clone(), tx);
        let result = workflow.execute_resume().await.unwrap();
        assert!(!result.success);
        assert_eq!(result.failed_files, 1);
        assert!(result
            .errors
            .iter()
            .any(|e| e.contains("No hash available")));

        let conn = db.lock().unwrap();
        let status: String = conn
            .query_row(
                "SELECT status FROM copy_tasks WHERE id = 'task-no-hash'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, checkpoint::STATUS_FAILED);
    }
}
