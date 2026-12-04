//! Convert single-destination workflow events to the NAS console's NDJSON stream.
use anyhow::Result;
use app_lib::workflow::{OffloadEvent, OffloadPhase, OffloadResult, OffloadWorkflow};
use serde::Serialize;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

const INTERVAL: Duration = Duration::from_millis(250);
const RATE_WINDOW: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Default)]
pub struct Inventory {
    pub total_files: usize,
    pub total_bytes: u64,
    pub completed_files: usize,
    pub completed_bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    #[serde(rename = "type")]
    kind: &'static str,
    phase: &'static str,
    file: Option<String>,
    file_bytes: u64,
    file_total: u64,
    completed_files: usize,
    total_files: usize,
    copied_bytes: u64,
    total_bytes: u64,
    bytes_per_second: Option<f64>,
    eta_seconds: Option<u64>,
}

struct Tracker {
    view: Snapshot,
    // Copy events from resume/retry are relative to that pass, not the whole job.
    pass_bytes: u64,
    file_start: u64,
    samples: VecDeque<(Instant, u64)>,
    last_advance: Instant,
}

impl Tracker {
    fn new(inventory: Inventory, now: Instant) -> Self {
        Self {
            view: Snapshot {
                kind: "progress",
                phase: "preflight",
                file: None,
                file_bytes: 0,
                file_total: 0,
                completed_files: inventory.completed_files,
                total_files: inventory.total_files,
                copied_bytes: inventory.completed_bytes,
                total_bytes: inventory.total_bytes,
                bytes_per_second: None,
                eta_seconds: None,
            },
            pass_bytes: 0,
            file_start: 0,
            samples: VecDeque::new(),
            last_advance: now,
        }
    }

    fn begin_phase(&mut self, phase: OffloadPhase, now: Instant) {
        self.view.phase = match phase {
            OffloadPhase::PreFlight => "preflight",
            OffloadPhase::SourceVerify => "sourceVerify",
            OffloadPhase::Copying => "copying",
            OffloadPhase::Verifying => "verifying",
            OffloadPhase::Sealing => "sealing",
            OffloadPhase::Complete => "complete",
            OffloadPhase::Failed => "failed",
            OffloadPhase::Terminated => "terminated",
            OffloadPhase::Cascading => "cascading",
            OffloadPhase::Transcoding => "transcoding",
            OffloadPhase::CloudSync => "cloudSync",
        };
        self.view.file = None;
        self.view.file_bytes = 0;
        self.view.file_total = 0;
        self.view.bytes_per_second = None;
        self.view.eta_seconds = None;
        self.pass_bytes = 0;
        self.file_start = 0;
        self.last_advance = now;
        self.samples.clear();
        if phase == OffloadPhase::Copying {
            self.samples.push_back((now, 0));
        }
        if phase == OffloadPhase::Complete {
            self.view.copied_bytes = self.view.total_bytes;
            self.view.completed_files = self.view.total_files;
        }
    }

    // Touch the rolling window at a bounded frequency, even for tiny files.
    // Use current-pass bytes so previously verified checkpoints add no speed.
    fn sample(&mut self, now: Instant) {
        while self.samples.len() >= 2 && now.duration_since(self.samples[1].0) >= RATE_WINDOW {
            self.samples.pop_front();
        }
        let Some(&(start, bytes)) = self.samples.front() else {
            return;
        };
        let span = now.duration_since(start);
        if span < INTERVAL {
            return;
        }
        let speed = if now.duration_since(self.last_advance) >= RATE_WINDOW {
            0.0
        } else {
            self.pass_bytes.saturating_sub(bytes) as f64 / span.as_secs_f64()
        };
        self.view.bytes_per_second = Some(speed);
        self.view.eta_seconds = (speed > 0.0).then(|| {
            ((self.view.total_bytes.saturating_sub(self.view.copied_bytes)) as f64 / speed).ceil()
                as u64
        });
        if now.duration_since(self.samples.back().unwrap().0) >= INTERVAL {
            self.samples.push_back((now, self.pass_bytes));
        }
    }

    fn apply(&mut self, event: OffloadEvent, now: Instant) -> bool {
        match event {
            OffloadEvent::PhaseChanged { phase, .. } => self.begin_phase(phase, now),
            OffloadEvent::FileCopyStarted {
                rel_path,
                file_size,
                ..
            } => {
                self.view.file = Some(rel_path);
                self.view.file_total = file_size;
                self.view.file_bytes = 0;
                self.file_start = self.pass_bytes;
            }
            OffloadEvent::JobProgress {
                completed_files,
                total_files,
                completed_bytes,
                total_bytes,
                phase,
                ..
            } => {
                self.view.total_files = self.view.total_files.max(total_files);
                self.view.total_bytes = self.view.total_bytes.max(total_bytes);
                if phase == OffloadPhase::Copying {
                    if completed_bytes > self.pass_bytes {
                        self.last_advance = now;
                    }
                    self.pass_bytes = completed_bytes;
                    self.view.copied_bytes =
                        self.view.total_bytes - total_bytes + completed_bytes.min(total_bytes);
                    self.view.completed_files =
                        self.view.total_files - total_files + completed_files.min(total_files);
                    self.view.file_bytes = completed_bytes
                        .saturating_sub(self.file_start)
                        .min(self.view.file_total);
                    self.sample(now);
                }
            }
            _ => return false,
        }
        true
    }
}

fn write_snapshot(view: &Snapshot) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, view)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

/// Report the validation step before a resumed workflow begins copying.
pub fn checking(file: &str, inventory: Inventory) -> Result<()> {
    if std::env::var("DIT_NAS_PROGRESS").as_deref() == Ok("1") {
        let mut tracker = Tracker::new(inventory, Instant::now());
        tracker.view.phase = "checking";
        tracker.view.file = Some(file.to_owned());
        write_snapshot(&tracker.view)?;
    }
    Ok(())
}

async fn report(mut events: UnboundedReceiver<OffloadEvent>, inventory: Inventory) -> Result<()> {
    let mut tracker = Tracker::new(inventory, Instant::now());
    let mut tick = tokio::time::interval(INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut dirty = true;
    loop {
        tokio::select! {
            event = events.recv() => {
                let Some(event) = event else { break };
                let phase_change = matches!(event, OffloadEvent::PhaseChanged { .. });
                if phase_change && dirty && tracker.view.file.is_some() {
                    write_snapshot(&tracker.view)?;
                }
                let first_file = tracker.view.file.is_none() && matches!(event, OffloadEvent::FileCopyStarted { .. });
                dirty |= tracker.apply(event, Instant::now());
                if phase_change || first_file {
                    write_snapshot(&tracker.view)?;
                    dirty = false;
                }
            }
            _ = tick.tick() => {
                if tracker.view.phase == "copying" {
                    tracker.sample(Instant::now());
                    dirty = true;
                }
                if dirty {
                    write_snapshot(&tracker.view)?;
                    dirty = false;
                }
            }
        }
    }
    if dirty {
        write_snapshot(&tracker.view)?;
    }
    Ok(())
}

pub async fn run(
    workflow: OffloadWorkflow,
    events: UnboundedReceiver<OffloadEvent>,
    resume: bool,
    inventory: Option<Inventory>,
) -> Result<OffloadResult> {
    let reporter = if std::env::var("DIT_NAS_PROGRESS").as_deref() == Ok("1") {
        Some(tokio::spawn(report(events, inventory.unwrap_or_default())))
    } else {
        drop(events);
        None
    };
    let result = if resume {
        workflow.execute_resume().await
    } else {
        workflow.execute().await
    };
    drop(workflow);
    if let Some(reporter) = reporter {
        reporter.await??;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copying(files: usize, bytes: u64) -> OffloadEvent {
        OffloadEvent::JobProgress {
            completed_files: files,
            total_files: 2,
            completed_bytes: bytes,
            total_bytes: 400,
            phase: OffloadPhase::Copying,
            elapsed_secs: 0.0,
            message: None,
        }
    }

    fn file(name: &str, size: u64) -> OffloadEvent {
        OffloadEvent::FileCopyStarted {
            rel_path: name.into(),
            file_size: size,
            dest_count: 1,
        }
    }

    #[test]
    fn progress_keeps_checkpoint_credit_out_of_speed_and_resets_each_file() {
        let start = Instant::now();
        let inventory = Inventory {
            total_files: 5,
            total_bytes: 1000,
            completed_files: 3,
            completed_bytes: 600,
        };
        let mut tracker = Tracker::new(inventory, start);
        tracker.begin_phase(OffloadPhase::Copying, start);
        tracker.apply(file("clips/one", 250), start);
        assert_eq!(tracker.view.copied_bytes, 600);
        assert!(tracker.view.eta_seconds.is_none());
        tracker.apply(copying(0, 100), start + Duration::from_secs(1));
        assert_eq!(tracker.view.file_bytes, 100);
        assert_eq!(tracker.view.copied_bytes, 700);
        assert_eq!(tracker.view.completed_files, 3);
        assert_eq!(tracker.view.bytes_per_second, Some(100.0));
        assert_eq!(tracker.view.eta_seconds, Some(3));
        tracker.apply(copying(1, 250), start + Duration::from_secs(2));
        tracker.apply(file("clips/two", 150), start + Duration::from_secs(2));
        tracker.apply(copying(1, 300), start + Duration::from_secs(3));
        assert_eq!(tracker.view.file_bytes, 50);
        assert_eq!(tracker.view.file_total, 150);
        assert_eq!(tracker.view.copied_bytes, 900);
        assert_eq!(tracker.view.completed_files, 4);
        tracker.sample(start + Duration::from_secs(8));
        assert_eq!(tracker.view.bytes_per_second, Some(0.0));
        assert_eq!(tracker.view.eta_seconds, None);
        tracker.begin_phase(OffloadPhase::Verifying, start + Duration::from_secs(9));
        assert_eq!(tracker.view.file, None);
        assert_eq!(tracker.view.bytes_per_second, None);
    }

    #[test]
    fn source_hashing_does_not_count_as_copying() {
        let start = Instant::now();
        let mut tracker = Tracker::new(Inventory::default(), start);
        tracker.begin_phase(OffloadPhase::SourceVerify, start);
        tracker.apply(
            OffloadEvent::JobProgress {
                completed_files: 1,
                total_files: 2,
                completed_bytes: 100,
                total_bytes: 250,
                phase: OffloadPhase::SourceVerify,
                elapsed_secs: 3.0,
                message: None,
            },
            start,
        );
        assert_eq!(tracker.view.total_bytes, 250);
        assert_eq!(tracker.view.copied_bytes, 0);
        assert_eq!(tracker.view.completed_files, 0);
        assert_eq!(tracker.view.bytes_per_second, None);
        assert_eq!(tracker.view.eta_seconds, None);
    }
}
