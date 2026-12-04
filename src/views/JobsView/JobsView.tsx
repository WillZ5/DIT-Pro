import { useState, useEffect, useCallback, useMemo, useRef } from "react";
import { safeInvoke, isTauri, IS_NAS, pickNasPath } from "../../utils/tauriCompat";
import { setActiveJobCount } from "../../state/activeJobCount";
import { useI18n, type TranslationKeys } from "../../i18n";
import { playChime, DEFAULT_SOUND_SETTINGS, type SoundSettings } from "../../utils/audioChimes";
import { sendDitNotification, DEFAULT_NOTIFICATION_SETTINGS, type NotificationSettings } from "../../utils/notifications";
import { isPathWithinMount, pathBasename, pathTail } from "../../utils/pathDisplay";
import "./JobsView.css";
import type {
  AppSettings,
  CommandResult,
  ConflictAction,
  ConflictResolution,
  FileConflict,
  JobInfo,
  OffloadEventEnvelope,
  OffloadPhase,
  VolumeInfoResponse,
  WorkflowPreset,
  StartOffloadRequest,
  ProxyFormat,
} from "../../types";

/** Translate backend status string to localized display text */
function translateStatus(status: string, t: TranslationKeys): string {
  const map: Record<string, string> = {
    completed: t.jobs.statusCompleted,
    completed_with_errors: t.jobs.statusCompletedWithErrors,
    copying: t.jobs.statusCopying,
    verifying: t.jobs.statusVerifying,
    failed: t.jobs.statusFailed,
    pending: t.jobs.statusPending,
    error: t.jobs.statusError,
    paused: t.jobs.statusPaused,
    terminated: t.jobs.statusTerminated,
    skipped: t.jobs.skippedFiles,
    conflict: t.jobs.conflicts,
  };
  return map[status] || status.toUpperCase();
}

function formatBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return "0 B";
  const k = 1024;
  const sizes = ["B", "KB", "MB", "GB", "TB"];
  const i = Math.min(Math.floor(Math.log(bytes) / Math.log(k)), sizes.length - 1);
  return `${parseFloat((bytes / Math.pow(k, i)).toFixed(1))} ${sizes[i]}`;
}

function formatSpeed(bytesPerSec: number): string {
  if (!bytesPerSec || bytesPerSec <= 0) return "0 B/s";
  return `${formatBytes(bytesPerSec)}/s`;
}

function formatDuration(secs: number): string {
  if (!Number.isFinite(secs) || secs <= 0) return "0s";
  if (secs > 0 && secs < 1) return "< 1s";
  const totalSecs = Math.max(1, Math.round(secs));
  if (totalSecs < 60) return `${totalSecs}s`;
  const m = Math.floor(totalSecs / 60);
  const s = totalSecs % 60;
  return `${m}m ${s}s`;
}

const LIVE_METRIC_SAMPLE_MS = 2000;
const SPEED_TIMELINE_MAX_POINTS = 240;

function clearTransientFileWarnings(warnings: string[], relPath: string): string[] {
  const prefixes = [
    `Verify failed: ${relPath} -`,
    `Copy failed for ${relPath}:`,
    `Primary copy failed for ${relPath}:`,
    `Cascade failed for ${relPath}:`,
  ];
  return warnings.filter((warning) => !prefixes.some((prefix) => warning.startsWith(prefix)));
}

function isTerminalPhase(phase: OffloadPhase): boolean {
  return phase === "Complete" || phase === "Failed" || phase === "Terminated";
}

function isTerminablePhase(phase: OffloadPhase): boolean {
  return !isTerminalPhase(phase);
}

/** Phase display configuration */
function usePhaseInfo(): Record<OffloadPhase, { label: string; color: string }> {
  const { t } = useI18n();
  return {
    PreFlight: { label: t.jobs.phasePreFlight, color: "#f0c987" },
    SourceVerify: { label: t.jobs.phaseSourceVerify, color: "#c58af9" },
    Copying: { label: t.jobs.phaseCopying, color: "#a8c7fa" },
    Cascading: { label: t.jobs.phaseCascading, color: "#f4b183" },
    Verifying: { label: t.jobs.phaseVerifying, color: "#7dd3c8" },
    Transcoding: { label: t.jobs.phaseTranscoding, color: "#c58af9" },
    CloudSync: { label: t.jobs.phaseCloudSync, color: "#8ab4f8" },
    Sealing: { label: t.jobs.phaseSealing, color: "#a8c7fa" },
    Complete: { label: t.jobs.phaseComplete, color: "#81c995" },
    Failed: { label: t.jobs.phaseFailed, color: "#f28b82" },
    Terminated: { label: t.jobs.statusTerminated, color: "#9da3b0" },
  };
}

/** Live state for an active offload tracked via events */
interface ActiveOffload {
  jobId: string;
  name: string;
  phase: OffloadPhase;
  phaseMessage: string;
  currentFile: string;
  completedFiles: number;
  totalFiles: number;
  completedBytes: number;
  totalBytes: number;
  elapsedSecs: number;
  warnings: string[];
  error: string | null;
  mhlPaths: string[];
  durationSecs: number;
  startedAt: number;
  phaseStartedElapsedSecs: number;
  lastBytesSnapshot: number;
  lastSnapshotTime: number;
  currentSpeed: number;
  isPaused: boolean;
  /** Chronological speed timeline preserving phase ordering (handles Copying→Verify→Copying retry) */
  speedTimeline: Array<{ phase: string; speed: number }>;
  failedFiles: number;
  sourceReleased: boolean;
  sourceReleasedPath: string;
  nasEta?: number | null;
  nasFileProgress?: { copiedBytes: number; totalBytes: number };
  nasDestinations?: NasDestination[];
  sourcePath?: string;
}

interface NasDestination {
  path: string;
  archive: string;
  state: string;
}

interface WorkspaceJob extends JobInfo {
  nasProgress?: {
    phase: string;
    file?: string | null;
    fileBytes?: number;
    fileTotal?: number;
    bytesPerSecond?: number | null;
    etaSeconds?: number | null;
  };
  nasDestinations?: NasDestination[];
  sourceAvailable?: boolean;
  nasError?: string;
}

const NAS_PHASES: Record<string, OffloadPhase> = {
  preflight: "PreFlight",
  checking: "PreFlight",
  resuming: "PreFlight",
  sourceverify: "SourceVerify",
  copying: "Copying",
  verifying: "Verifying",
  sealing: "Sealing",
  complete: "Sealing",
};

interface SpaceIssueInfo {
  path: string;
  availableBytes: number;
  requiredBytes: number;
  deficitBytes: number;
}

interface SourceSizeInfo {
  totalFiles: number;
  totalBytes: number;
}

type QueueFilter = "all" | "running" | "attention" | "completed";

function matchesLiveFilter(job: ActiveOffload, filter: QueueFilter): boolean {
  switch (filter) {
    case "all": return true;
    case "running": return isTerminablePhase(job.phase) && !job.isPaused;
    case "attention": return job.phase === "Failed" || job.isPaused;
    case "completed": return job.phase === "Complete";
  }
}

function matchesHistoryFilter(job: JobInfo, filter: QueueFilter): boolean {
  switch (filter) {
    case "all": return true;
    case "running": return false;
    case "attention": return job.failedTasks > 0 || ["failed", "error", "conflict", "completed_with_errors", "paused", "pending", "copying", "verifying"].includes(job.status);
    case "completed": return job.status === "completed";
  }
}

function createActiveOffload(jobId: string, name: string): ActiveOffload {
  const now = Date.now();
  return {
    jobId,
    name,
    phase: "PreFlight",
    phaseMessage: "Starting...",
    currentFile: "",
    completedFiles: 0,
    totalFiles: 0,
    completedBytes: 0,
    totalBytes: 0,
    elapsedSecs: 0,
    warnings: [],
    error: null,
    mhlPaths: [],
    durationSecs: 0,
    startedAt: now,
    phaseStartedElapsedSecs: 0,
    lastBytesSnapshot: 0,
    lastSnapshotTime: now,
    currentSpeed: 0,
    isPaused: false,
    speedTimeline: [],
    failedFiles: 0,
    sourceReleased: false,
    sourceReleasedPath: "",
  };
}

function nasOffload(job: WorkspaceJob): ActiveOffload {
  const progress = job.nasProgress;
  return {
    ...createActiveOffload(job.id, job.name),
    phase: NAS_PHASES[(progress?.phase || job.status).toLowerCase()] || "PreFlight",
    phaseMessage: "",
    currentFile: progress?.file || "",
    completedFiles: job.completedTasks,
    totalFiles: job.totalTasks,
    completedBytes: job.copiedBytes,
    totalBytes: job.totalBytes,
    currentSpeed: progress?.bytesPerSecond || 0,
    nasEta: progress?.etaSeconds ?? null,
    nasFileProgress: progress?.file && progress.fileTotal && progress.fileBytes !== undefined
      ? { copiedBytes: Math.min(progress.fileBytes, progress.fileTotal), totalBytes: progress.fileTotal }
      : undefined,
    nasDestinations: job.nasDestinations,
    sourcePath: job.sourcePath,
  };
}

function NasDestinations({ destinations }: { destinations?: NasDestination[] }) {
  const { t } = useI18n();
  if (!destinations?.length) return null;
  return destinations.map((destination) => (
    <div className="job-detail-item" key={destination.archive}>
      <span className="job-detail-label">{t.jobs.destinations}</span>
      <span className="job-detail-value job-detail-file" title={destination.archive}>
        {destination.archive}
      </span>
      <span className="job-detail-label">{translateStatus(destination.state, t)}</span>
    </div>
  ));
}

// ─── Conflict Resolution Dialog ─────────────────────────────────────────

// ─── Space Check Dialog ──────────────────────────────────────────────────

interface SpaceCheckDialogProps {
  issues: SpaceIssueInfo[];
  onClose: () => void;
  onProceedAnyway: () => void;
}

function SpaceCheckDialog({ issues, onClose, onProceedAnyway }: SpaceCheckDialogProps) {
  const { t } = useI18n();
  return (
    <div className="dialog-overlay" onClick={onClose}>
      <div className="dialog" onClick={(e) => e.stopPropagation()} style={{ maxWidth: 560 }}>
        <div className="dialog-header">
          <h3 style={{ color: "var(--color-danger)" }}>{t.jobs.spaceCheckTitle}</h3>
          <button className="dialog-close" onClick={onClose}>&times;</button>
        </div>
        <div className="dialog-body">
          <p style={{ marginBottom: 16, color: "var(--color-muted)" }}>{t.jobs.spaceCheckDesc}</p>
          <table className="conflict-table" style={{ width: "100%" }}>
            <thead>
              <tr>
                <th style={{ textAlign: "left" }}>{t.jobs.spaceCheckDest}</th>
                <th style={{ textAlign: "right" }}>{t.jobs.spaceCheckAvailable}</th>
                <th style={{ textAlign: "right" }}>{t.jobs.spaceCheckRequired}</th>
                <th style={{ textAlign: "right" }}>{t.jobs.spaceCheckDeficit}</th>
              </tr>
            </thead>
            <tbody>
              {issues.map((issue, i) => (
                <tr key={i}>
                  <td style={{ fontSize: 13, wordBreak: "break-all" }}>{issue.path}</td>
                  <td style={{ textAlign: "right", color: "var(--color-warning)" }}>{formatBytes(issue.availableBytes)}</td>
                  <td style={{ textAlign: "right" }}>{formatBytes(issue.requiredBytes)}</td>
                  <td style={{ textAlign: "right", color: "var(--color-danger)", fontWeight: 600 }}>-{formatBytes(issue.deficitBytes)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <p style={{ marginTop: 16, fontSize: 12, color: "var(--color-warning)" }}>{t.jobs.spaceCheckWarning}</p>
        </div>
        <div className="dialog-footer" style={{ justifyContent: "flex-end", gap: 8 }}>
          <button className="btn-secondary" onClick={onProceedAnyway}>{t.jobs.spaceCheckProceedAnyway}</button>
          <button className="btn-primary" onClick={onClose}>OK</button>
        </div>
      </div>
    </div>
  );
}

// ─── Source Released Modal (prominent eject notification) ─────────────────

interface SourceReleasedModalProps {
  volumeName: string;
  onDismiss: () => void;
}

function SourceReleasedModal({ volumeName, onDismiss }: SourceReleasedModalProps) {
  const { t } = useI18n();

  useEffect(() => {
    const timer = setTimeout(onDismiss, 15_000); // auto-dismiss after 15s
    return () => clearTimeout(timer);
  }, [onDismiss]);

  return (
    <div className="source-released-modal-overlay" onClick={onDismiss}>
      <div className="source-released-modal" onClick={(e) => e.stopPropagation()}>
        <div className="source-released-modal-icon">&#x23CF;</div>
        <h3>{t.jobs.sourceReleasedTitle}</h3>
        <p>{t.jobs.sourceReleasedBody.replace("{volume}", volumeName)}</p>
        <button className="btn-primary" onClick={onDismiss}>{t.jobs.sourceReleasedDismiss}</button>
      </div>
    </div>
  );
}

// ─── Conflict Resolution Dialog ──────────────────────────────────────────

interface ConflictResolutionDialogProps {
  conflicts: FileConflict[];
  onResolve: (resolutions: ConflictResolution[]) => void;
  onCancel: () => void;
}

function ConflictResolutionDialog({ conflicts, onResolve, onCancel }: ConflictResolutionDialogProps) {
  const { t } = useI18n();
  const [actions, setActions] = useState<Map<string, ConflictAction>>(
    () => new Map(conflicts.map((c) => [`${c.relPath}::${c.destPath}`, "skip"]))
  );

  const setAction = (key: string, action: ConflictAction) => {
    setActions((prev) => {
      const next = new Map(prev);
      next.set(key, action);
      return next;
    });
  };

  const applyAll = (action: ConflictAction) => {
    setActions(new Map(conflicts.map((c) => [`${c.relPath}::${c.destPath}`, action])));
  };

  const handleProceed = () => {
    const resolutions: ConflictResolution[] = conflicts.map((c) => ({
      relPath: c.relPath,
      destPath: c.destPath,
      action: actions.get(`${c.relPath}::${c.destPath}`) || "skip",
    }));
    onResolve(resolutions);
  };

  return (
    <div className="dialog-overlay" onClick={onCancel}>
      <div className="dialog dialog--wide" onClick={(e) => e.stopPropagation()}>
        <div className="dialog-header">
          <h3>{t.jobs.conflictsDetected}</h3>
          <button className="dialog-close" onClick={onCancel}>&times;</button>
        </div>

        <div className="dialog-body">
          <p className="conflict-desc">{t.jobs.conflictsDesc}</p>
          <p className="conflict-count">
            {t.jobs.conflictCount.replace("{count}", String(conflicts.length))}
          </p>

          {/* Apply-all buttons */}
          <div className="conflict-apply-all">
            <span>{t.jobs.conflictApplyAll}:</span>
            <button className="btn-sm btn-secondary" onClick={() => applyAll("skip")}>{t.jobs.conflictSkip}</button>
            <button className="btn-sm btn-secondary" onClick={() => applyAll("overwrite")}>{t.jobs.conflictOverwrite}</button>
            <button className="btn-sm btn-secondary" onClick={() => applyAll("keepBoth")}>{t.jobs.conflictKeepBoth}</button>
          </div>

          {/* Conflict table */}
          <div className="conflict-table-wrapper">
            <table className="conflict-table">
              <thead>
                <tr>
                  <th>{t.jobs.conflictFile}</th>
                  <th>{t.jobs.conflictSource}</th>
                  <th>{t.jobs.conflictDest}</th>
                  <th>{t.jobs.conflictAction}</th>
                </tr>
              </thead>
              <tbody>
                {conflicts.map((c) => {
                  const key = `${c.relPath}::${c.destPath}`;
                  const currentAction = actions.get(key) || "skip";
                  const destName = c.destPath ? pathTail(c.destPath, 2) : "—";
                  return (
                    <tr key={key} className={c.sameSize ? "" : "conflict-row--diff"}>
                      <td className="conflict-cell-file" title={c.relPath}>
                        <span className="conflict-filename">{c.relPath}</span>
                        <span className={`conflict-size-badge ${c.sameSize ? "conflict-size-same" : "conflict-size-diff"}`}>
                          {c.sameSize ? t.jobs.conflictSameSize : t.jobs.conflictDiffSize}
                        </span>
                        {c.sameHash !== null && c.sameSize && (
                          <span className={`conflict-size-badge ${c.sameHash ? "conflict-size-same" : "conflict-size-diff"}`}>
                            {c.sameHash ? t.jobs.conflictSameHash : t.jobs.conflictDiffHash}
                          </span>
                        )}
                      </td>
                      <td className="conflict-cell-info">
                        <span>{formatBytes(c.sourceSize)}</span>
                        {c.sourceModified && <span className="conflict-date">{c.sourceModified}</span>}
                        {c.sourceHash && <span className="conflict-date" title={c.sourceHash}>XXH64: {c.sourceHash.slice(0, 12)}…</span>}
                      </td>
                      <td className="conflict-cell-info" title={c.destPath}>
                        <span>{formatBytes(c.destSize)}</span>
                        {c.destModified && <span className="conflict-date">{c.destModified}</span>}
                        {c.destHash && <span className="conflict-date" title={c.destHash}>XXH64: {c.destHash.slice(0, 12)}…</span>}
                        <span className="conflict-dest-name">{destName}</span>
                      </td>
                      <td className="conflict-cell-action">
                        <select
                          value={currentAction}
                          onChange={(e) => setAction(key, e.target.value as ConflictAction)}
                          className="conflict-select"
                        >
                          <option value="skip">{t.jobs.conflictSkip}</option>
                          <option value="overwrite">{t.jobs.conflictOverwrite}</option>
                          <option value="keepBoth">{t.jobs.conflictKeepBoth}</option>
                        </select>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </div>

        <div className="dialog-footer">
          <button className="btn-secondary" onClick={onCancel}>{t.common.cancel}</button>
          <button className="btn-primary" onClick={handleProceed}>{t.jobs.conflictProceed}</button>
        </div>
      </div>
    </div>
  );
}

// ─── New Offload Dialog ─────────────────────────────────────────────────

interface NewOffloadDialogProps {
  onStart: (request: StartOffloadRequest) => void;
  onCancel: () => void;
  initialSourcePath?: string;
}

function NewOffloadDialog({ onStart, onCancel, initialSourcePath }: NewOffloadDialogProps) {
  const { t, locale } = useI18n();
  const [name, setName] = useState(() => {
    const now = new Date();
    const dateStr = now.toLocaleDateString(locale === "zh" ? "zh-CN" : "en-US", {
      month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit",
    });
    return `${locale === "zh" ? "拷贝" : "Offload"} ${dateStr}`;
  });
  const [sourcePath, setSourcePath] = useState(initialSourcePath || "");
  const [destPaths, setDestPaths] = useState<string[]>([]);
  const [presets, setPresets] = useState<WorkflowPreset[]>([]);
  const [selectedPresetId, setSelectedPresetId] = useState<string | null>(null);
  const [defaultsState, setDefaultsState] = useState<"loading" | "ready" | "fallback">("loading");
  const defaultsReady = defaultsState !== "loading";

  // Speed priority auto-sort
  const [speedPriority, setSpeedPriority] = useState(false);

  // Preset mount check state
  const [presetUnavailablePaths, setPresetUnavailablePaths] = useState<string[]>([]);

  // Offload options (can be overridden by preset or loaded from settings)
  const [hashAlgorithms, setHashAlgorithms] = useState<string[]>(["XXH64", "SHA256"]);
  const [sourceVerify, setSourceVerify] = useState(true);
  const [postVerify, setPostVerify] = useState(true);
  const [generateMhl, setGenerateMhl] = useState(true);
  const [cascade, setCascade] = useState(false);
  const [generateProxies, setGenerateProxies] = useState(false);
  const [proxyFormat, setProxyFormat] = useState<ProxyFormat>("H264");
  const [proxyWidth, setProxyWidth] = useState(1920);
  const [proxyBurnTC, setProxyBurnTC] = useState(true);

  // Load presets + default settings
  useEffect(() => {
    let current = true;
    safeInvoke<CommandResult<WorkflowPreset[]>>("list_presets").then((result) => {
      if (current && result.success && result.data) {
        setPresets(result.data);
      }
    }).catch((err) => console.error("Failed to load workflow presets", err));
    // Load default offload options from settings
    safeInvoke<CommandResult<AppSettings>>("get_settings").then((result) => {
      if (!current) return;
      const options = result.data?.offload;
      if (!result.success || !options) {
        setDefaultsState("fallback");
        return;
      }
      if (options.hashAlgorithms?.length) setHashAlgorithms(options.hashAlgorithms);
      setSourceVerify(options.sourceVerify ?? true);
      setPostVerify(options.postVerify ?? true);
      setGenerateMhl(options.generateMhl ?? true);
      setCascade(options.cascade ?? false);
      setDefaultsState("ready");
    }).catch(() => { if (current) setDefaultsState("fallback"); });
    return () => { current = false; };
  }, []);

  const handleSelectSource = async () => {
    if (IS_NAS) {
      const path = await pickNasPath("source", { title: t.jobs.sourceCard });
      if (path) setSourcePath(path);
    } else if (isTauri()) {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const path = await open({ directory: true, title: t.jobs.sourceCard });
      if (path) setSourcePath(path as string);
    } else {
      setSourcePath("/Volumes/ALEXA_A001");
    }
  };

  const handleAddDest = async () => {
    if (IS_NAS) {
      const path = await pickNasPath("destination", { title: t.jobs.destinations });
      if (path) setDestPaths((current) => current.includes(path) ? current : [...current, path]);
    } else if (isTauri()) {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const path = await open({ directory: true, title: t.jobs.destinations });
      if (path && !destPaths.includes(path as string)) {
        setDestPaths([...destPaths, path as string]);
      }
    } else {
      const demoPath = `/Volumes/RAID_SHUTTLE_0${destPaths.length + 1}`;
      if (!destPaths.includes(demoPath)) setDestPaths([...destPaths, demoPath]);
    }
  };

  const handleRemoveDest = (index: number) => {
    setDestPaths(destPaths.filter((_, i) => i !== index));
  };

  // Benchmark speeds cache: path → bytes/sec
  const [benchmarkSpeeds, setBenchmarkSpeeds] = useState<Record<string, number>>({});
  const [benchmarking, setBenchmarking] = useState(false);

  // Move destination up/down for reorder (manual reorder disables speedPriority)
  const handleMoveDest = (index: number, direction: "up" | "down") => {
    const newIdx = direction === "up" ? index - 1 : index + 1;
    if (newIdx < 0 || newIdx >= destPaths.length) return;
    setSpeedPriority(false);
    setDestPaths((prev) => {
      const updated = [...prev];
      [updated[index], updated[newIdx]] = [updated[newIdx], updated[index]];
      return updated;
    });
  };

  // Discard a pending sort if the operator changes the selection while
  // benchmarking. Only the current destination list may be sent to the worker.
  const speedCache = useRef<Record<string, number>>({});
  useEffect(() => {
    if (!speedPriority || !cascade || destPaths.length < 2) {
      setBenchmarking(false);
      return;
    }
    let cancelled = false;
    const sortBySpeed = async () => {
      setBenchmarking(true);
      try {
        for (const path of destPaths) {
          if (speedCache.current[path] !== undefined) continue;
          const result = await safeInvoke<CommandResult<number>>("benchmark_dest_speed", { path });
          if (cancelled) return;
          speedCache.current[path] = result.success && result.data ? result.data : 0;
        }
        const speeds = { ...speedCache.current };
        setBenchmarkSpeeds(speeds);
        const sorted = [...destPaths].sort((a, b) => speeds[b] - speeds[a]);
        if (sorted.some((path, i) => path !== destPaths[i])) setDestPaths(sorted);
      } catch {
        // Keep the operator's order when the benchmark is unavailable.
      } finally {
        if (!cancelled) setBenchmarking(false);
      }
    };
    void sortBySpeed();
    return () => { cancelled = true; };
  }, [cascade, speedPriority, destPaths]);

  const handleApplyPreset = async (presetId: string) => {
    const preset = presets.find((p) => p.id === presetId);
    if (!preset) {
      setSelectedPresetId(null);
      return;
    }
    setSelectedPresetId(presetId);
    setHashAlgorithms(preset.hashAlgorithms);
    setSourceVerify(preset.sourceVerify);
    setPostVerify(preset.postVerify);
    setGenerateMhl(preset.generateMhl);
    setCascade(preset.cascade);
    setGenerateProxies(preset.generateProxies);
    if (preset.proxyConfig) {
      setProxyFormat(preset.proxyConfig.format);
      setProxyWidth(preset.proxyConfig.width);
      setProxyBurnTC(preset.proxyConfig.burnTimecode);
    }
    setPresetUnavailablePaths([]);

    if (preset.defaultDestPaths.length > 0) {
      // Check which preset destinations are currently mounted
      const volResult = await safeInvoke<CommandResult<VolumeInfoResponse[]>>("list_volumes");
      const mountedPaths = new Set(
        volResult.success && volResult.data
          ? volResult.data.map((v: VolumeInfoResponse) => v.mountPoint)
          : []
      );

      const available: string[] = [];
      const unavailable: string[] = [];
      for (const p of preset.defaultDestPaths) {
        const isMounted = Array.from(mountedPaths).some((mp) => isPathWithinMount(p, mp));
        if (isMounted) {
          available.push(p);
        } else {
          unavailable.push(p);
        }
      }
      setDestPaths(available);
      if (unavailable.length > 0) {
        setPresetUnavailablePaths(unavailable);
      }
    }
  };

  const toggleAlgorithm = (algo: string) => {
    if (hashAlgorithms.includes(algo)) {
      if (hashAlgorithms.length > 1) {
        setHashAlgorithms(hashAlgorithms.filter((a) => a !== algo));
      }
    } else {
      setHashAlgorithms([...hashAlgorithms, algo]);
    }
    setSelectedPresetId(null);
  };

  const canStart = defaultsReady && sourcePath !== "" && destPaths.length > 0 && !benchmarking;

  const handleStart = () => {
    onStart({
      name,
      sourcePath,
      destPaths,
      hashAlgorithms: IS_NAS ? ["XXH64", "SHA256"] : hashAlgorithms,
      sourceVerify: IS_NAS || sourceVerify,
      postVerify: IS_NAS || postVerify,
      generateMhl: IS_NAS || generateMhl,
      cascade: !IS_NAS && cascade,
      generateProxies: !IS_NAS && generateProxies,
      proxyConfig: {
        format: proxyFormat,
        width: proxyWidth,
        burnTimecode: proxyBurnTC,
        crf: 24, // Default CRF
      },
    });
  };

  return (
    <div className="dialog-overlay" onClick={onCancel}>
      <div className="dialog offload-setup" role="dialog" aria-modal="true" aria-labelledby="offload-setup-title" onClick={(e) => e.stopPropagation()}>
        <div className="dialog-header">
          <h3 id="offload-setup-title">{t.jobs.dialogTitle}</h3>
          <button className="dialog-close" aria-label={t.common.close} onClick={onCancel}>
            &times;
          </button>
        </div>

        <div className="dialog-body">
          {/* Job Name */}
          <div className="form-group">
            <label htmlFor="offload-job-name">{t.jobs.jobName}</label>
            <input
              type="text"
              id="offload-job-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t.jobs.jobNamePlaceholder}
            />
          </div>

          {/* Source */}
          <div className="form-group">
            <label htmlFor="offload-source">{t.jobs.sourceCard}</label>
            <div className="path-selector">
              <input
                type="text"
                id="offload-source"
                value={sourcePath}
                readOnly
                placeholder={t.jobs.sourcePlaceholder}
              />
              <button className="btn-secondary" onClick={handleSelectSource}>
                {t.common.browse}
              </button>
            </div>
          </div>

          {/* Destinations (multi) */}
          <div className="form-group">
            <label>
              {t.jobs.destinations}{" "}
              <span className="label-hint">
                ({destPaths.length} {t.jobs.selected})
              </span>
            </label>
            <div className="dest-list">
              {destPaths.map((path, i) => (
                <div key={`dest-${i}`} className="dest-item">
                  <div className="dest-reorder-btns">
                    <button
                      className="btn-reorder"
                      disabled={i === 0 || (cascade && speedPriority)}
                      onClick={() => handleMoveDest(i, "up")}
                      title="Move up"
                    >&#9650;</button>
                    <button
                      className="btn-reorder"
                      disabled={i === destPaths.length - 1 || (cascade && speedPriority)}
                      onClick={() => handleMoveDest(i, "down")}
                      title="Move down"
                    >&#9660;</button>
                  </div>
                  <span className="dest-index">{i === 0 && cascade ? t.jobs.primary : `${t.jobs.dest} ${i + 1}`}</span>
                  <span className="dest-path" title={path}>{path}</span>
                  {benchmarkSpeeds[path] > 0 && (
                    <span className="dest-speed" style={{ fontSize: 11, color: "var(--color-muted)", marginLeft: 4 }}>
                      {formatSpeed(benchmarkSpeeds[path])}
                    </span>
                  )}
                  <button
                    className="btn-icon btn-remove"
                    onClick={() => handleRemoveDest(i)}
                    title={t.common.delete}
                  >
                    &times;
                  </button>
                </div>
              ))}
              <button className="btn-secondary btn-add-dest" onClick={handleAddDest}>
                {t.jobs.addDest}
              </button>
            </div>
            {benchmarking && (
              <p className="speed-priority-hint">{t.jobs.speedPriorityBenchmarking}</p>
            )}
            {speedPriority && cascade && !benchmarking && (
              <p className="speed-priority-hint">{t.jobs.speedPriorityHint}</p>
            )}
            {presetUnavailablePaths.length > 0 && (
              <div className="preset-unavailable-notice">
                <p>{t.jobs.presetPathsUnavailable}</p>
                <ul>
                  {presetUnavailablePaths.map((p, i) => (
                    <li key={i} className="unavailable-path">{p}</li>
                  ))}
                </ul>
              </div>
            )}
          </div>

          {/* Preset selector */}
          {defaultsState === "fallback" && (
            <p className="preset-unavailable-notice" role="status">{t.jobs.defaultsFallback}</p>
          )}
          <div className="form-group">
            <label htmlFor="offload-preset">{t.jobs.workflowPreset}</label>
            <select
              id="offload-preset"
              disabled={!defaultsReady}
              value={selectedPresetId || ""}
              onChange={(e) =>
                e.target.value
                  ? handleApplyPreset(e.target.value)
                  : setSelectedPresetId(null)
              }
            >
              <option value="">{t.jobs.customConfig}</option>
              {presets.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </div>

          {/* Options Grid */}
          {IS_NAS && <p className="preset-unavailable-notice" role="status">{t.common.nasManagedOptions}</p>}
          <div className="form-group">
            <label>{t.jobs.options}</label>
            <div className="options-grid">
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  checked={IS_NAS || sourceVerify}
                  disabled={IS_NAS || !defaultsReady}
                  onChange={(e) => {
                    setSourceVerify(e.target.checked);
                    setSelectedPresetId(null);
                  }}
                />
                {t.jobs.sourceVerify}
              </label>
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  checked={IS_NAS || postVerify}
                  disabled={IS_NAS || !defaultsReady}
                  onChange={(e) => {
                    setPostVerify(e.target.checked);
                    setSelectedPresetId(null);
                  }}
                />
                {t.jobs.postVerify}
              </label>
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  checked={IS_NAS || generateMhl}
                  disabled={IS_NAS || !defaultsReady}
                  onChange={(e) => {
                    setGenerateMhl(e.target.checked);
                    setSelectedPresetId(null);
                  }}
                />
                {t.jobs.generateMhl}
              </label>
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  checked={!IS_NAS && cascade}
                  disabled={IS_NAS || !defaultsReady}
                  onChange={(e) => {
                    setCascade(e.target.checked);
                    setSelectedPresetId(null);
                  }}
                />
                {t.jobs.cascadeCopy}
              </label>
              {!IS_NAS && cascade && (
                <label className="checkbox-label speed-priority-label">
                  <input
                    type="checkbox"
                    checked={speedPriority}
                    onChange={(e) => setSpeedPriority(e.target.checked)}
                  />
                  {t.jobs.speedPriority}
                </label>
              )}
            </div>
          </div>

          {/* Proxy Generation */}
          <div className="form-group">
            <label className="checkbox-label">
              <input
                type="checkbox"
                checked={!IS_NAS && generateProxies}
                disabled={IS_NAS}
                onChange={(e) => {
                  setGenerateProxies(e.target.checked);
                  setSelectedPresetId(null);
                }}
              />
              {t.jobs.generateProxies}
            </label>
            {!IS_NAS && generateProxies && (
              <div className="proxy-settings-grid">
                <div className="proxy-setting-item">
                  <label>{t.jobs.proxyFormat}</label>
                  <select value={proxyFormat} onChange={(e) => {
                    setProxyFormat(e.target.value as ProxyFormat);
                    setSelectedPresetId(null);
                  }}>
                    <option value="H264">H.264 (MP4)</option>
                    <option value="ProResProxy">ProRes Proxy (MOV)</option>
                  </select>
                </div>
                <div className="proxy-setting-item">
                  <label>{t.jobs.proxyWidth}</label>
                  <select value={proxyWidth} onChange={(e) => {
                    setProxyWidth(Number(e.target.value));
                    setSelectedPresetId(null);
                  }}>
                    <option value={1920}>1920 (1080p)</option>
                    <option value={1280}>1280 (720p)</option>
                    <option value={960}>960 (540p)</option>
                  </select>
                </div>
                <div className="proxy-setting-item">
                  <label className="checkbox-label" style={{ marginTop: 24 }}>
                    <input
                      type="checkbox"
                      checked={proxyBurnTC}
                      onChange={(e) => {
                        setProxyBurnTC(e.target.checked);
                        setSelectedPresetId(null);
                      }}
                    />
                    {t.jobs.proxyBurnTC}
                  </label>
                </div>
              </div>
            )}
          </div>

          {/* Hash Algorithms */}
          <div className="form-group">
            <label>{t.jobs.hashAlgorithms}</label>
            <div className="options-grid">
              {["XXH64", "XXH3", "XXH128", "SHA256", "MD5"].map((algo) => (
                <label key={algo} className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={IS_NAS ? ["XXH64", "SHA256"].includes(algo) : hashAlgorithms.includes(algo)}
                    disabled={IS_NAS || !defaultsReady}
                    onChange={() => toggleAlgorithm(algo)}
                  />
                  {algo}
                </label>
              ))}
            </div>
          </div>

          {/* Cascade info */}
          {!IS_NAS && cascade && destPaths.length >= 2 && (
            <div className="info-banner">
              {t.jobs.cascadeInfo.split("{dest}")[0]}
              <strong>{pathBasename(destPaths[0])}</strong>
              {t.jobs.cascadeInfo.split("{dest}")[1].replace("{count}", String(destPaths.length - 1))}
            </div>
          )}
        </div>

        <div className="dialog-footer">
          <button className="btn-secondary" onClick={onCancel}>
            {t.common.cancel}
          </button>
          <button
            className="btn-primary"
            onClick={handleStart}
            disabled={!canStart}
          >
            {defaultsReady ? t.jobs.startOffload : t.common.loading}
          </button>
        </div>
      </div>
    </div>
  );
}

// ─── Main Jobs View ─────────────────────────────────────────────────────

export function JobsView() {
  const { t } = useI18n();
  const PHASE_INFO = usePhaseInfo();

  // Stable ref for `t` — lets the event handler always read the latest
  // translations without restarting the listener when language changes.
  const tRef = useRef(t);
  useEffect(() => { tRef.current = t; }, [t]);

  const [jobs, setJobs] = useState<WorkspaceJob[]>([]);
  const [jobsLoaded, setJobsLoaded] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [activeOffloads, setActiveOffloads] = useState<
    Map<string, ActiveOffload>
  >(new Map());
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showNewDialog, setShowNewDialog] = useState(false);
  const [quickCopySource, setQuickCopySource] = useState<string | undefined>();
  const [expandedJobId, setExpandedJobId] = useState<string | null>(null);
  const [selectedJobs, setSelectedJobs] = useState<Set<string>>(new Set());
  const [queueFilter, setQueueFilter] = useState<QueueFilter>("all");
  const [showTerminateConfirm, setShowTerminateConfirm] = useState(false);
  const [terminateTarget, setTerminateTarget] = useState<string | string[] | null>(null);
  const [showDeleteConfirm, setShowDeleteConfirm] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<string | string[] | null>(null);
  // Conflict detection state
  const [pendingRequest, setPendingRequest] = useState<StartOffloadRequest | null>(null);
  const [detectedConflicts, setDetectedConflicts] = useState<FileConflict[]>([]);
  const [showConflictDialog, setShowConflictDialog] = useState(false);
  // Space check state
  const [spaceIssues, setSpaceIssues] = useState<SpaceIssueInfo[]>([]);
  const [showSpaceDialog, setShowSpaceDialog] = useState(false);
  const [pendingSpaceRequest, setPendingSpaceRequest] = useState<StartOffloadRequest | null>(null);

  // Source released modal state
  const [showSourceReleasedModal, setShowSourceReleasedModal] = useState(false);
  const [sourceReleasedVolumeName, setSourceReleasedVolumeName] = useState("");

  // Sound + notification settings refs (loaded once, used in event handler without re-subscribe)
  const soundSettingsRef = useRef<SoundSettings>(DEFAULT_SOUND_SETTINGS);
  const notifSettingsRef = useRef<NotificationSettings>(DEFAULT_NOTIFICATION_SETTINGS);
  const nasJobStatuses = useRef<Map<string, string> | null>(null);
  const jobsRequest = useRef({ sequence: 0 });
  useEffect(() => {
    safeInvoke<CommandResult<AppSettings>>("get_settings").then((result) => {
      if (result.success && result.data) {
        if (result.data.sound) soundSettingsRef.current = result.data.sound;
        if (result.data.notification) notifSettingsRef.current = result.data.notification;
      }
    });
  }, []);

  useEffect(() => {
    if (!IS_NAS) return;
    const update = (event: Event) => {
      soundSettingsRef.current = (event as CustomEvent<SoundSettings>).detail;
    };
    window.addEventListener("dit-sound-settings", update);
    return () => window.removeEventListener("dit-sound-settings", update);
  }, []);

  // Report active job count for exit confirmation dialog
  useEffect(() => {
    const running = Array.from(activeOffloads.values()).filter(
      (o) => isTerminablePhase(o.phase)
    );
    setActiveJobCount(running.length);
    return () => setActiveJobCount(0);
  }, [activeOffloads]);

  const loadJobs = useCallback(async () => {
    const request = ++jobsRequest.current.sequence;
    try {
      const result = await safeInvoke<CommandResult<WorkspaceJob[]>>("list_jobs");
      if (request !== jobsRequest.current.sequence) return;
      if (result.success && result.data) {
        if (IS_NAS) {
          const previous = nasJobStatuses.current;
          if (previous) {
            for (const job of result.data) {
              const status = previous.get(job.id);
              if (status === "pending" || status === "copying" || status === "verifying") {
                if (job.status === "completed") playChime("taskComplete", soundSettingsRef.current);
                if (["failed", "error", "completed_with_errors"].includes(job.status)) {
                  playChime("taskFailed", soundSettingsRef.current);
                }
              }
            }
          }
          nasJobStatuses.current = new Map(result.data.map((job) => [job.id, job.status]));
        }
        setJobs(result.data);
        setJobsLoaded(true);
        setListError(null);
      } else {
        setListError(result.error || tRef.current.jobs.jobListFailed);
      }
    } catch (err) {
      if (request === jobsRequest.current.sequence) setListError(String(err));
    }
  }, []);

  // Poll DB jobs (for completed/historical jobs)
  useEffect(() => {
    const request = jobsRequest.current;
    let mounted = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      await loadJobs();
      if (mounted) timer = setTimeout(poll, IS_NAS ? 1000 : 3000);
    };
    void poll();
    return () => {
      mounted = false;
      request.sequence++;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [loadJobs]);

  // Listen for quick-copy events from VolumeView
  useEffect(() => {
    const handler = (e: Event) => {
      const detail = (e as CustomEvent<{ mountPoint: string }>).detail;
      if (detail?.mountPoint) {
        setQuickCopySource(detail.mountPoint);
        setShowNewDialog(true);
      }
    };
    window.addEventListener("dit-quick-copy", handler);
    return () => window.removeEventListener("dit-quick-copy", handler);
  }, []);

  // Listen for real-time offload events (only in Tauri)
  useEffect(() => {
    if (!isTauri()) return;
    let unlisten: (() => void) | null = null;
    let cancelled = false;

    const setup = async () => {
      const { listen } = await import("@tauri-apps/api/event");
      const unlistenFn = await listen<OffloadEventEnvelope>("offload-event", (event) => {
        const { jobId, event: ev } = event.payload;

        setActiveOffloads((prev) => {
          const next = new Map(prev);
          let offload = next.get(jobId);

          // If the ActiveOffload doesn't exist yet (event arrived before
          // executeStartOffload registered it), auto-create a placeholder
          // so we never silently drop events.
          if (!offload) {
            offload = createActiveOffload(jobId, "");
            next.set(jobId, offload);
          }

          const updated = { ...offload };
          const now = Date.now();

          switch (ev.type) {
            case "phaseChanged":
              // Reset progress counters on phase transition to prevent
              // stale 100% from previous phase flashing in the progress bar
              if (ev.phase !== updated.phase) {
                updated.completedBytes = 0;
                updated.totalBytes = 0;
                updated.completedFiles = 0;
                updated.totalFiles = 0;
                updated.currentSpeed = 0;
                updated.lastBytesSnapshot = 0;
                updated.lastSnapshotTime = Date.now();
                updated.phaseStartedElapsedSecs = updated.elapsedSecs;
              }
              updated.phase = ev.phase;
              updated.phaseMessage = ev.message;
              // Populate name from the first PhaseChanged event (fixes race
              // condition where events arrive before start_offload returns)
              if (ev.name && !updated.name) {
                updated.name = ev.name;
              }
              break;

            case "sourceHashCompleted":
              updated.currentFile = `[HASH] ${ev.relPath}`;
              updated.completedFiles = ev.fileIndex + 1;
              updated.totalFiles = ev.totalFiles;
              break;

            case "fileCopyStarted":
              updated.currentFile = ev.relPath;
              updated.warnings = clearTransientFileWarnings(updated.warnings, ev.relPath);
              break;

            case "fileCopyCompleted": {
              updated.currentFile = `[COPIED] ${ev.relPath}`;
              updated.completedFiles = ev.fileIndex + 1;
              updated.totalFiles = ev.totalFiles;
              updated.warnings = clearTransientFileWarnings(updated.warnings, ev.relPath);
              break;
            }

            case "fileVerified":
              updated.currentFile = `${ev.verified ? "[OK]" : "[FAIL]"} ${ev.relPath}${ev.destPath ? ` → ${pathBasename(ev.destPath) || ev.destPath}` : ""}`;
              if (!ev.verified && ev.mismatchDetail) {
                updated.warnings = [
                  ...clearTransientFileWarnings(updated.warnings, ev.relPath),
                  `Verify failed: ${ev.relPath} - ${ev.mismatchDetail}`,
                ];
              } else if (ev.verified) {
                updated.warnings = clearTransientFileWarnings(updated.warnings, ev.relPath);
              }
              break;

            case "proxyTranscodeStarted":
              updated.phase = "Transcoding";
              updated.currentFile = `[PROXY] ${ev.relPath}`;
              updated.completedFiles = ev.fileIndex;
              updated.totalFiles = ev.totalFiles;
              updated.phaseMessage = `Transcoding ${ev.fileIndex + 1}/${ev.totalFiles}`;
              updated.currentSpeed = 0;
              break;

            case "proxyTranscodeCompleted":
              updated.phase = "Transcoding";
              updated.currentFile = `[PROXY OK] ${ev.relPath}`;
              updated.completedFiles = ev.fileIndex + 1;
              updated.totalFiles = ev.totalFiles;
              updated.phaseMessage = `Transcoded ${ev.fileIndex + 1}/${ev.totalFiles}`;
              updated.currentSpeed = 0;
              break;

            case "jobProgress": {
              // If currently paused, ignore stale progress events
              if (updated.isPaused) break;

              // Detect phase change — reset speed baseline
              const phaseChanged = ev.phase !== updated.phase;
              if (phaseChanged) {
                updated.lastBytesSnapshot = ev.completedBytes;
                updated.lastSnapshotTime = now;
                updated.currentSpeed = 0;
                updated.phaseMessage = ev.message || "";
                updated.phaseStartedElapsedSecs = ev.elapsedSecs;
              }

              const shouldSample =
                phaseChanged ||
                now - updated.lastSnapshotTime >= LIVE_METRIC_SAMPLE_MS ||
                (ev.totalBytes > 0 && ev.completedBytes >= ev.totalBytes);

              if (!shouldSample) break;

              const dt = Math.max((now - updated.lastSnapshotTime) / 1000, 0);
              const db = ev.completedBytes - updated.lastBytesSnapshot;

              updated.completedFiles = ev.completedFiles;
              updated.totalFiles = ev.totalFiles;
              updated.completedBytes = ev.completedBytes;
              updated.totalBytes = ev.totalBytes;
              updated.phase = ev.phase;
              updated.elapsedSecs = ev.elapsedSecs;
              if (ev.message) {
                updated.phaseMessage = ev.message;
              }

              if (!phaseChanged && dt > 0) {
                const speed = Math.max(0, db / dt);
                updated.currentSpeed = speed;
                if (speed > 0) {
                  const phase = updated.phase;
                  // Append to chronological timeline (preserves phase ordering)
                  const tl = [...updated.speedTimeline, { phase, speed }];
                  updated.speedTimeline =
                    tl.length > SPEED_TIMELINE_MAX_POINTS
                      ? tl.slice(-SPEED_TIMELINE_MAX_POINTS)
                      : tl;
                }
              }
              updated.lastBytesSnapshot = ev.completedBytes;
              updated.lastSnapshotTime = now;
              break;
            }

            case "warning":
              updated.warnings = [...updated.warnings, ev.message];
              playChime("warning", soundSettingsRef.current);
              break;

            case "sourceReleased": {
              updated.sourceReleased = true;
              updated.sourceReleasedPath = ev.sourcePath;

              // Extract volume name from path (e.g. "/Volumes/ALEXA_A001" → "ALEXA_A001")
              const volName = pathBasename(ev.sourcePath || "") || ev.sourcePath;
              setSourceReleasedVolumeName(volName);
              setShowSourceReleasedModal(true);

              playChime("sourceReleased", soundSettingsRef.current);
              sendDitNotification("sourceReleased", "DIT Pro", `Source released: ${volName}`, notifSettingsRef.current);
              break;
            }

            case "complete": {
              const evFailedFiles = ev.failedFiles ?? 0;
              updated.failedFiles = evFailedFiles;
              if (evFailedFiles > 0) {
                updated.phase = "Failed";
                updated.phaseMessage = `${evFailedFiles} ${tRef.current.jobs.filesFailed}`;
                playChime("taskFailed", soundSettingsRef.current);
                sendDitNotification("taskFailed", "DIT Pro", `${evFailedFiles} files failed`, notifSettingsRef.current);
              } else {
                updated.phase = "Complete";
                updated.phaseMessage = tRef.current.jobs.phaseOffloadComplete;
                playChime("taskComplete", soundSettingsRef.current);
                sendDitNotification("taskComplete", "DIT Pro", tRef.current.jobs.phaseOffloadComplete, notifSettingsRef.current);
              }
              updated.completedFiles = Math.max(0, ev.totalFiles - evFailedFiles);
              updated.totalFiles = ev.totalFiles;
              updated.completedBytes = ev.totalBytes;
              updated.totalBytes = ev.totalBytes;
              updated.durationSecs = ev.durationSecs;
              updated.mhlPaths = ev.mhlPaths ?? [];
              updated.currentSpeed = 0;
              loadJobs();
              break;
            }

            case "error":
              updated.phase = "Failed";
              updated.error = ev.message;
              updated.phaseMessage = ev.message;
              updated.currentSpeed = 0;
              playChime("taskFailed", soundSettingsRef.current);
              sendDitNotification("taskFailed", "DIT Pro", ev.message || "Offload failed", notifSettingsRef.current);
              loadJobs();
              break;

            case "fileSkipped":
              updated.warnings = [...updated.warnings, `${tRef.current.jobs.skippedFiles}: ${ev.relPath} (${ev.reason})`];
              break;

            case "duplicateConflict":
              updated.warnings = [
                ...updated.warnings,
                `${tRef.current.jobs.conflicts}: ${ev.relPath} — src:${ev.sourceHash.slice(0, 8)}… vs dest:${ev.destHash.slice(0, 8)}…`,
              ];
              break;

            case "paused":
              updated.isPaused = true;
              updated.phaseMessage = tRef.current.jobs.phasePaused;
              updated.currentSpeed = 0;
              break;

            case "resumed":
              updated.isPaused = false;
              updated.phaseMessage = tRef.current.jobs.phaseResumed;
              // Reset speed baseline to avoid spike after pause gap
              updated.lastBytesSnapshot = updated.completedBytes;
              updated.lastSnapshotTime = now;
              updated.currentSpeed = 0;
              break;

            case "terminated":
              updated.phase = "Terminated";
              updated.phaseMessage = tRef.current.jobs.phaseTerminated;
              updated.currentSpeed = 0;
              updated.isPaused = false;
              loadJobs();
              break;
          }

          next.set(jobId, updated);
          return next;
        });
      });
      if (cancelled) {
        unlistenFn(); // Cleanup immediately if component already unmounted
      } else {
        unlisten = unlistenFn;
      }
    };

    setup();
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [loadJobs]);

  // Actually start the offload (called directly or after conflict resolution)
  const executeStartOffload = async (request: StartOffloadRequest) => {
    try {
      setLoading(true);
      const result = await safeInvoke<CommandResult<string>>("start_offload", {
        request,
      });

      if (result.success && result.data) {
        if (IS_NAS) {
          await loadJobs();
          return;
        }
        const jobId = result.data;

        // Register ActiveOffload IMMEDIATELY so that any events already
        // queued by the backend will find their target in the map.
        // (The backend starts emitting events as soon as start_offload returns.)
        setActiveOffloads((prev) => {
          const next = new Map(prev);
          const existing = next.get(jobId);
          if (existing) {
            // Event listener created this entry early with empty name —
            // merge the real name while keeping the latest state.
            next.set(jobId, { ...existing, name: request.name });
            return next;
          }
          next.set(jobId, createActiveOffload(jobId, request.name));
          return next;
        });
      } else {
        setError(result.error || "Failed to start offload");
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setLoading(false);
    }
  };

  const checkConflictsAndStart = async (request: StartOffloadRequest) => {
    const result = await safeInvoke<CommandResult<FileConflict[]>>("detect_conflicts", {
      sourcePath: request.sourcePath,
      destPaths: request.destPaths,
    });
    if (!result.success || !Array.isArray(result.data)) {
      throw new Error(result.error || t.jobs.conflictCheckFailed);
    }
    if (result.data.length === 0) {
      await executeStartOffload(request);
      return;
    }
    setPendingRequest(request);
    setDetectedConflicts(result.data);
    setShowConflictDialog(true);
    setLoading(false);
  };

  const handleStartOffload = async (request: StartOffloadRequest) => {
    setShowNewDialog(false);
    setQuickCopySource(undefined);
    setError(null);

    try {
      setLoading(true);

      // Step 1: Scan source to get total size
      const sizeResult = await safeInvoke<CommandResult<SourceSizeInfo>>(
        "scan_source_size",
        { sourcePath: request.sourcePath }
      );
      if (!sizeResult.success || !sizeResult.data) {
        setError(sizeResult.error || "Failed to scan source");
        setLoading(false);
        return;
      }
      const { totalBytes } = sizeResult.data;

      // Step 2: Pre-flight space check on all destinations
      const destinations = request.destPaths.map((p) => [p, totalBytes] as [string, number]);
      const spaceResult = await safeInvoke<CommandResult<SpaceIssueInfo[]>>(
        "preflight_check",
        { destinations }
      );
      if (!spaceResult.success) {
        // Command itself failed — treat as blocking error
        setError(spaceResult.error || "Failed to check destination space");
        setLoading(false);
        return;
      }
      if (spaceResult.data && spaceResult.data.length > 0) {
        // Space insufficient — show dialog with option to proceed anyway
        setSpaceIssues(spaceResult.data);
        setPendingSpaceRequest(request);
        setShowSpaceDialog(true);
        setLoading(false);
        return;
      }

      await checkConflictsAndStart(request);
    } catch (err) {
      setError(String(err));
      setLoading(false);
    }
  };

  // Called when user resolves conflicts in the dialog
  const handleConflictResolved = async (resolutions: ConflictResolution[]) => {
    setShowConflictDialog(false);
    setDetectedConflicts([]);
    if (!pendingRequest) return;

    const requestWithResolutions: StartOffloadRequest = {
      ...pendingRequest,
      conflictResolutions: resolutions,
    };
    setPendingRequest(null);
    await executeStartOffload(requestWithResolutions);
  };

  // Called when user clicks "Proceed Anyway" in the space check dialog
  const handleSpaceProceedAnyway = async () => {
    setShowSpaceDialog(false);
    setSpaceIssues([]);
    if (pendingSpaceRequest) {
      const req = pendingSpaceRequest;
      setPendingSpaceRequest(null);
      // Continue with conflict detection, then start offload
      try {
        setLoading(true);
        await checkConflictsAndStart(req);
      } catch (err) {
        setError(String(err));
        setLoading(false);
      }
    }
  };

  const handleConflictCancel = () => {
    setShowConflictDialog(false);
    setDetectedConflicts([]);
    setPendingRequest(null);
    setLoading(false);
  };

  const handleRecover = async (jobId: string, missingHandle = false) => {
    try {
      setError(null);
      if (IS_NAS) {
        const result = await safeInvoke<CommandResult<string>>("resume_offload", { jobId });
        if (!result.success) setError(result.error || t.jobs.actionFailed);
        await loadJobs();
        return;
      }
      // Guard only live workflows. Terminal active cards can be recovered in
      // the same UI session without requiring an app restart.
      const existingActive = activeOffloads.get(jobId);
      if (!missingHandle && existingActive && isTerminablePhase(existingActive.phase)) return;
      // 1. Register ActiveOffload FIRST so the event listener can match events
      //    from the moment the backend starts emitting (fixes race condition where
      //    events were dropped because ActiveOffload wasn't in the map yet)
      const job = jobs.find((j) => j.id === jobId);
      setActiveOffloads((prev) => {
        const next = new Map(prev);
        next.set(jobId, createActiveOffload(jobId, job?.name || "Resumed Offload"));
        return next;
      });
      // 2. Then call backend resume
      const result = await safeInvoke<CommandResult<string>>("resume_offload", {
        jobId,
      });
      if (!result.success) {
        // Failed — remove the ActiveOffload we pre-registered
        setActiveOffloads((prev) => {
          const next = new Map(prev);
          next.delete(jobId);
          return next;
        });
        setError(result.error || "Recovery failed");
      }
      await loadJobs();
    } catch (err) {
      // On error, clean up the pre-registered ActiveOffload
      setActiveOffloads((prev) => {
        const next = new Map(prev);
        next.delete(jobId);
        return next;
      });
      setError(String(err));
    }
  };

  // Re-run a completed/failed/terminated job with its saved config
  const handleRerun = async (jobId: string) => {
    try {
      setError(null);
      const result = await safeInvoke<CommandResult<string>>("rerun_offload", {
        originalJobId: jobId,
      });
      if (result.success && result.data) {
        if (IS_NAS) {
          await loadJobs();
          return;
        }
        const newJobId = result.data;
        // Pre-register the new ActiveOffload
        const origJob = jobs.find((j) => j.id === jobId);
        const rerunName = origJob ? `${origJob.name} (Re-run)` : "Re-run";
        setActiveOffloads((prev) => {
          const next = new Map(prev);
          next.set(newJobId, createActiveOffload(newJobId, rerunName));
          return next;
        });
        await loadJobs();
      } else {
        setError(result.error || t.jobs.rerunFailed);
      }
    } catch (err) {
      setError(String(err));
    }
  };

  // Toast state for brief feedback messages
  const [toast, setToast] = useState<string | null>(null);
  const showToast = (msg: string) => {
    setToast(msg);
    setTimeout(() => setToast(null), 2500);
  };

  // Save a job's config as a new workflow preset
  const handleSaveAsPreset = async (jobId: string, jobName: string) => {
    const presetName = window.prompt(t.jobs.saveAsPresetName, jobName);
    if (!presetName) return;
    try {
      const result = await safeInvoke<CommandResult<unknown>>("save_job_as_preset", {
        jobId,
        presetName,
      });
      if (result.success) {
        setError(null);
        showToast(`${t.jobs.saveAsPresetSuccess}: ${presetName}`);
      } else {
        setError(result.error || t.jobs.saveAsPresetFailed);
      }
    } catch (err) {
      setError(String(err));
    }
  };

  const getStatusColor = (status: string): string => {
    switch (status) {
      case "completed":
        return "#81c995";
      case "copying":
      case "verifying":
        return "#a8c7fa";
      case "failed":
      case "error":
      case "completed_with_errors":
        return "#f28b82";
      case "pending":
      case "paused":
        return "#f0c987";
      case "terminated":
        return "#9da3b0";
      case "skipped":
        return "#7d8494";
      case "conflict":
        return "#f4b183";
      default:
        return "#7d8494";
    }
  };

  const getStatusBadgeClass = (status: string): string => {
    switch (status) {
      case "completed":
        return "status-badge status-badge--completed";
      case "copying":
      case "verifying":
        return "status-badge status-badge--active";
      case "failed":
      case "error":
      case "completed_with_errors":
        return "status-badge status-badge--failed";
      case "pending":
        return "status-badge status-badge--pending";
      case "paused":
        return "status-badge status-badge--paused";
      case "terminated":
        return "status-badge status-badge--terminated";
      case "skipped":
        return "status-badge status-badge--completed";
      case "conflict":
        return "status-badge status-badge--pending";
      default:
        return "status-badge";
    }
  };

  // Combine active offloads (sorted newest first) + DB jobs
  const activeList = useMemo(
    () => IS_NAS
      ? jobs.filter((job) => job.status === "copying" || job.status === "verifying").map(nasOffload)
      : Array.from(activeOffloads.values()).sort((a, b) => b.startedAt - a.startedAt),
    [activeOffloads, jobs]
  );

  // Filter out DB jobs that already have an active offload tracker
  const dbOnlyJobs = useMemo(() => {
    const activeJobIds = new Set(activeList.map((o) => o.jobId));
    return jobs.filter((j) => !activeJobIds.has(j.id));
  }, [activeList, jobs]);

  const filters: { id: QueueFilter; label: string }[] = [
    { id: "all", label: t.jobs.allJobs },
    { id: "running", label: t.jobs.runningJobs },
    { id: "attention", label: t.jobs.attentionJobs },
    { id: "completed", label: t.jobs.finishedJobs },
  ];
  const visibleLive = activeList.filter((job) => matchesLiveFilter(job, queueFilter));
  const visibleHistory = dbOnlyJobs.filter((job) => matchesHistoryFilter(job, queueFilter));
  const visibleIds = [...visibleLive.map((job) => job.jobId), ...visibleHistory.map((job) => job.id)];
  const runningIds = visibleLive.filter((job) => !job.isPaused && isTerminablePhase(job.phase)).map((job) => job.jobId);
  const pausedLive = visibleLive.filter((job) => job.isPaused && isTerminablePhase(job.phase));
  const pausedHistory = visibleHistory.filter((job) => job.status === "paused");
  const terminableIds = visibleLive.filter((job) => isTerminablePhase(job.phase)).map((job) => job.jobId);
  if (IS_NAS) terminableIds.push(...pausedHistory.map((job) => job.id));
  const selectedIds = visibleIds.filter((id) => selectedJobs.has(id));
  const selectedRunning = runningIds.filter((id) => selectedJobs.has(id));
  const selectedTerminable = terminableIds.filter((id) => selectedJobs.has(id));
  const selectedDeletable = IS_NAS ? [] : selectedIds.filter((id) => !terminableIds.includes(id));

  const changeFilter = (filter: QueueFilter) => {
    setQueueFilter(filter);
    setSelectedJobs(new Set());
  };

  const toggleSelectJob = (jobId: string) => {
    setSelectedJobs((prev) => {
      const next = new Set(prev);
      if (next.has(jobId)) next.delete(jobId);
      else next.add(jobId);
      return next;
    });
  };

  // Batch commands only return a count. Use the per-job result to update the
  // right cards when one workflow finishes between selection and execution.
  const runJobCommand = async (command: "pause_offload" | "terminate_offload" | "delete_job", ids: string[]) => {
    setError(null);
    const failures: string[] = [];
    const succeeded = new Set<string>();
    for (const jobId of ids) {
      try {
        const result = await safeInvoke<CommandResult<boolean>>(command, { jobId });
        if (result.success) {
          succeeded.add(jobId);
        } else {
          failures.push(result.error || t.jobs.actionFailed);
        }
      } catch (err) {
        failures.push(String(err));
      }
    }
    if (succeeded.size > 0) {
      setActiveOffloads((prev) => {
        const next = new Map(prev);
        for (const id of succeeded) {
          if (command === "delete_job") {
            next.delete(id);
            continue;
          }
          const job = next.get(id);
          if (!job || isTerminalPhase(job.phase)) continue;
          if (command === "pause_offload") {
            next.set(id, { ...job, isPaused: true, phaseMessage: t.jobs.phasePaused, currentSpeed: 0 });
          } else {
            next.set(id, { ...job, phase: "Terminated", phaseMessage: t.jobs.phaseTerminated, currentSpeed: 0, isPaused: false });
          }
        }
        return next;
      });
      setSelectedJobs((prev) => new Set([...prev].filter((id) => !succeeded.has(id))));
    }
    if (failures.length) setError([...new Set(failures)].join("\n"));
    await loadJobs();
  };

  const handleResumePaused = async (jobId: string) => {
    try {
      setError(null);
      const result = await safeInvoke<CommandResult<boolean>>("resume_paused_offload", { jobId });
      if (!result.success) {
        if (IS_NAS) {
          setError(result.error || t.jobs.actionFailed);
          await loadJobs();
          return;
        }
        // The native command returns an unsuccessful result when the handle
        // has disappeared. Recover from checkpoints as for a persisted job.
        await handleRecover(jobId, true);
        return;
      }
      setActiveOffloads((prev) => {
        const job = prev.get(jobId);
        if (!job || isTerminalPhase(job.phase)) return prev;
        const next = new Map(prev);
        next.set(jobId, { ...job, isPaused: false, phaseMessage: t.jobs.phaseResuming, lastBytesSnapshot: job.completedBytes, lastSnapshotTime: Date.now() });
        return next;
      });
      await loadJobs();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleTerminateConfirm = (target: string | string[]) => {
    setTerminateTarget(target);
    setShowTerminateConfirm(true);
  };

  const handleTerminateExecute = async () => {
    if (!terminateTarget) return;
    setShowTerminateConfirm(false);
    setTerminateTarget(null);
    await runJobCommand("terminate_offload", Array.isArray(terminateTarget) ? terminateTarget : [terminateTarget]);
  };

  const handleDeleteConfirm = (target: string | string[]) => {
    setDeleteTarget(target);
    setShowDeleteConfirm(true);
  };

  const handleDeleteExecute = async () => {
    if (!deleteTarget) return;
    setShowDeleteConfirm(false);
    setDeleteTarget(null);
    await runJobCommand("delete_job", Array.isArray(deleteTarget) ? deleteTarget : [deleteTarget]);
  };

  const handleResumeAll = async () => {
    for (const job of pausedLive) await handleResumePaused(job.jobId);
    for (const job of pausedHistory) {
      if (IS_NAS) await handleResumePaused(job.id);
      else await handleRecover(job.id);
    }
  };

  const isJobActive = (status: string) =>
    ["copying", "verifying"].includes(status);

  const isJobPaused = (status: string) => status === "paused";

  return (
    <div className="jobs-view">
      <div className="view-header">
        <h2>{t.jobs.title}</h2>
        <button
          className="btn-primary"
          onClick={() => setShowNewDialog(true)}
          disabled={loading}
        >
          {loading ? t.jobs.starting : t.jobs.newOffload}
        </button>
      </div>

      {error && (
        <div className="error-banner" role="alert">
          <span>{error}</span>
          <button onClick={() => setError(null)}>{t.common.dismiss}</button>
        </div>
      )}

      {/* New Offload Dialog */}
      {showNewDialog && (
        <NewOffloadDialog
          onStart={handleStartOffload}
          onCancel={() => { setShowNewDialog(false); setQuickCopySource(undefined); }}
          initialSourcePath={quickCopySource}
        />
      )}

      {/* Space Check Dialog */}
      {showSpaceDialog && spaceIssues.length > 0 && (
        <SpaceCheckDialog
          issues={spaceIssues}
          onClose={() => { setShowSpaceDialog(false); setSpaceIssues([]); setPendingSpaceRequest(null); }}
          onProceedAnyway={handleSpaceProceedAnyway}
        />
      )}

      {/* Source Released Modal */}
      {showSourceReleasedModal && (
        <SourceReleasedModal
          volumeName={sourceReleasedVolumeName}
          onDismiss={() => setShowSourceReleasedModal(false)}
        />
      )}

      {/* Conflict Resolution Dialog */}
      {showConflictDialog && detectedConflicts.length > 0 && (
        <ConflictResolutionDialog
          conflicts={detectedConflicts}
          onResolve={handleConflictResolved}
          onCancel={handleConflictCancel}
        />
      )}

      {(activeList.length > 0 || dbOnlyJobs.length > 0) && (
        <div className="queue-filters" role="group" aria-label={t.jobs.title}>
          {filters.map(({ id, label }) => (
            <button key={id} type="button" className={`queue-filter queue-filter--${id}`}
              aria-pressed={queueFilter === id} onClick={() => changeFilter(id)}>
              <span className="queue-filter-label">{label}</span>
              <strong>{activeList.filter((job) => matchesLiveFilter(job, id)).length +
                dbOnlyJobs.filter((job) => matchesHistoryFilter(job, id)).length}</strong>
            </button>
          ))}
        </div>
      )}

      {visibleIds.length > 0 && (
        <div className="job-toolbar">
          <label className="queue-select-all">
            <input type="checkbox" className="job-checkbox"
              checked={selectedIds.length === visibleIds.length}
              ref={(node) => { if (node) node.indeterminate = selectedIds.length > 0 && selectedIds.length < visibleIds.length; }}
              onChange={(e) => setSelectedJobs(new Set(e.target.checked ? visibleIds : []))} />
            {t.jobs.selectAll}
          </label>
          <div className="job-toolbar-group">
            {selectedIds.length > 0 ? (
              <>
                {selectedRunning.length > 0 && (
                  <button className="btn-toolbar" onClick={() => runJobCommand("pause_offload", selectedRunning)}>
                    {t.jobs.pauseSelected} ({selectedRunning.length})
                  </button>
                )}
                {selectedTerminable.length > 0 && (
                  <button className="btn-toolbar btn-toolbar--danger" onClick={() => handleTerminateConfirm(selectedTerminable)}>
                    {t.jobs.terminateSelected} ({selectedTerminable.length})
                  </button>
                )}
                {selectedDeletable.length > 0 && (
                  <button className="btn-toolbar btn-toolbar--danger" onClick={() => handleDeleteConfirm(selectedDeletable)}>
                    {t.jobs.deleteSelected} ({selectedDeletable.length})
                  </button>
                )}
              </>
            ) : (
              <>
                {runningIds.length > 0 && <button className="btn-toolbar" onClick={() => runJobCommand("pause_offload", runningIds)}>{t.jobs.pauseAll}</button>}
                {pausedLive.length + pausedHistory.length > 0 && <button className="btn-toolbar" onClick={handleResumeAll}>{t.jobs.resumeAll}</button>}
                {terminableIds.length > 0 && <button className="btn-toolbar btn-toolbar--danger" onClick={() => handleTerminateConfirm(terminableIds)}>{t.jobs.terminateAll}</button>}
              </>
            )}
          </div>
        </div>
      )}

      {listError && <div className="error-banner" role="alert">{listError}</div>}
      {visibleIds.length === 0 ? (
        jobsLoaded && (!listError || activeList.length + dbOnlyJobs.length > 0) ? (
          <div className="empty-state queue-empty">
            <svg className="queue-empty-icon" viewBox="0 0 48 48" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
              <rect x="8" y="10" width="32" height="27" rx="4" />
              <path d="M8 28h32M15 32.5h5M17 20h14m-4-4 4 4-4 4" />
            </svg>
            {activeList.length + dbOnlyJobs.length === 0 ? (
              <>
                <h3>{t.jobs.noJobs}</h3>
                <p>{t.jobs.noJobsHint}</p>
              </>
            ) : (
              <>
                <h3>{t.jobs.noMatchingJobs}</h3>
                <button className="btn-secondary" onClick={() => changeFilter("all")}>{t.jobs.allJobs}</button>
              </>
            )}
          </div>
        ) : !listError && <div className="queue-loading" role="status">{t.common.loading}</div>
      ) : (
        <div className="jobs-list">
          {/* Active offloads with live event data */}
          {visibleLive.map((offload) => {
            const phaseInfo = PHASE_INFO[offload.phase];
            const pct =
              offload.totalBytes > 0
                ? (offload.completedBytes / offload.totalBytes) * 100
                : offload.totalFiles > 0
                  ? (offload.completedFiles / offload.totalFiles) * 100
                  : 0;
            const isRunning =
              offload.phase !== "Complete" && offload.phase !== "Failed" && offload.phase !== "Terminated";
            const phaseElapsedSecs = Math.max(0, offload.elapsedSecs - offload.phaseStartedElapsedSecs);
            const phaseAverageSpeed =
              phaseElapsedSecs > 0 && offload.completedBytes > 0
                ? offload.completedBytes / phaseElapsedSecs
                : 0;
            const eta = IS_NAS ? offload.nasEta ?? 0
              : isRunning && phaseAverageSpeed > 0
                ? (offload.totalBytes - offload.completedBytes) / phaseAverageSpeed
                : 0;
            const fileProgress = offload.nasFileProgress;
            const fileProgressText = fileProgress
              ? `${Math.floor(fileProgress.copiedBytes * 100 / fileProgress.totalBytes)}% (${formatBytes(fileProgress.copiedBytes)} / ${formatBytes(fileProgress.totalBytes)})`
              : null;

            const isExpanded = expandedJobId === offload.jobId;

            return (
              <div
                key={offload.jobId}
                className={`job-card ${isRunning ? "job-card--active" : ""} ${offload.phase === "Failed" ? "job-card--failed" : ""} ${offload.phase === "Complete" ? "job-card--complete" : ""}`}
              >
                <div className="job-info">
                  <div className="job-header">
                    <input
                      type="checkbox"
                      className="job-checkbox"
                      aria-label={offload.name || offload.jobId}
                      checked={selectedJobs.has(offload.jobId)}
                      onChange={() => toggleSelectJob(offload.jobId)}
                    />
                    <button type="button" className="job-name" aria-expanded={isExpanded}
                      onClick={() => setExpandedJobId(isExpanded ? null : offload.jobId)}>
                      {offload.name || `Offload ${offload.jobId.slice(0, 8)}…`}
                    </button>
                    <div className="job-header-right">
                      <span
                        className="job-phase-badge"
                        style={{
                          backgroundColor: phaseInfo.color + "1c",
                          color: phaseInfo.color,
                          borderColor: phaseInfo.color + "33",
                        }}
                      >
                        {offload.isPaused ? t.jobs.statusPaused : phaseInfo.label}
                      </span>
                      {isRunning && !offload.isPaused && (
                        <>
                          <button className="btn-pause" onClick={() => runJobCommand("pause_offload", [offload.jobId])} title={t.jobs.pause}>
                            &#x23F8;
                          </button>
                          <button className="btn-terminate" onClick={() => handleTerminateConfirm(offload.jobId)} title={t.jobs.terminate}>
                            &#x23F9;
                          </button>
                        </>
                      )}
                      {isRunning && offload.isPaused && (
                        <>
                          <button className="btn-resume" onClick={() => handleResumePaused(offload.jobId)} title={t.jobs.resume}>
                            &#x25B6;
                          </button>
                          <button className="btn-terminate" onClick={() => handleTerminateConfirm(offload.jobId)} title={t.jobs.terminate}>
                            &#x23F9;
                          </button>
                        </>
                      )}
                      <button
                        className={`job-expand-btn ${isExpanded ? "job-expand-btn--open" : ""}`}
                        onClick={() => setExpandedJobId(isExpanded ? null : offload.jobId)}
                        aria-expanded={isExpanded}
                        title={t.jobs.details}
                      >
                        <svg width="14" height="14" viewBox="0 0 14 14" fill="none">
                          <path d="M4 5.5L7 8.5L10 5.5" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round"/>
                        </svg>
                      </button>
                    </div>
                  </div>

                  <div className="job-details">
                    {offload.currentFile && (
                      <span className="job-current-file" title={offload.currentFile}>
                        {offload.currentFile}
                      </span>
                    )}
                    {!offload.currentFile && offload.sourcePath && (
                      <span className="job-source" title={offload.sourcePath}>{offload.sourcePath}</span>
                    )}
                    <span className="job-stats">
                      {fileProgressText && <>{fileProgressText}{" \u00B7 "}</>}
                      {offload.completedFiles}/{offload.totalFiles} {t.common.files}
                      {offload.totalBytes > 0 && (
                        <>
                          {" \u00B7 "}
                          {formatBytes(offload.completedBytes)} /{" "}
                          {formatBytes(offload.totalBytes)}
                        </>
                      )}
                      {isRunning && offload.currentSpeed > 0 && (
                        <>
                          {" \u00B7 "}
                          {formatSpeed(offload.currentSpeed)}
                        </>
                      )}
                      {isRunning && eta > 0 && (
                        <>
                          {" \u00B7 ETA "}
                          {formatDuration(eta)}
                        </>
                      )}
                      {offload.elapsedSecs > 0 && (
                        <>
                          {" \u00B7 "}
                          {formatDuration(offload.elapsedSecs)}
                        </>
                      )}
                    </span>
                  </div>
                </div>

                <div className="job-progress">
                  <div
                    className={`progress-bar ${isRunning ? "progress-bar--animated" : ""}`}
                    style={{
                      width: `${Math.min(pct, 100)}%`,
                      backgroundColor: phaseInfo.color,
                    }}
                  />
                </div>

                {/* Expandable detail panel */}
                {isExpanded && (
                  <div className="job-detail-panel">
                    <div className="job-detail-grid">
                      <NasDestinations destinations={offload.nasDestinations} />
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.jobs.currentFile}</span>
                        <span className="job-detail-value job-detail-file" title={offload.currentFile}>
                          {offload.currentFile || "—"}
                        </span>
                        {fileProgressText && <span className="job-detail-value">{fileProgressText}</span>}
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.jobs.speed}</span>
                        <span className="job-detail-value">
                          {offload.currentSpeed > 0 ? formatSpeed(offload.currentSpeed) : "—"}
                        </span>
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.jobs.elapsed}</span>
                        <span className="job-detail-value">
                          {offload.elapsedSecs > 0 ? formatDuration(offload.elapsedSecs) : "—"}
                        </span>
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.jobs.eta}</span>
                        <span className="job-detail-value">
                          {isRunning && eta > 0 ? formatDuration(eta) : "—"}
                        </span>
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.reports.colFiles}</span>
                        <span className="job-detail-value">
                          {offload.completedFiles} / {offload.totalFiles}
                        </span>
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.reports.colSize}</span>
                        <span className="job-detail-value">
                          {formatBytes(offload.completedBytes)} / {formatBytes(offload.totalBytes)}
                        </span>
                      </div>
                    </div>

                    {/* Unified speed chart (timeline-based, handles phase repeats like Copying→Verify→Copying) */}
                    {offload.speedTimeline.length > 0 && (() => {
                      const timeline = offload.speedTimeline;

                      // Split timeline into contiguous segments by phase transitions
                      type Segment = { phase: string; color: string; label: string; data: number[]; offset: number };
                      const segments: Segment[] = [];
                      let segStart = 0;
                      for (let i = 0; i <= timeline.length; i++) {
                        if (i === timeline.length || (i > 0 && timeline[i].phase !== timeline[i - 1].phase)) {
                          const phase = timeline[segStart].phase;
                          const info = PHASE_INFO[phase as OffloadPhase];
                          const raw = timeline.slice(segStart, i).map((p) => p.speed);
                          // Smooth
                          const WIN = 5;
                          const smoothed = raw.map((_, idx) => {
                            const s = Math.max(0, idx - Math.floor(WIN / 2));
                            const e = Math.min(raw.length, idx + Math.floor(WIN / 2) + 1);
                            let sum = 0;
                            for (let j = s; j < e; j++) sum += raw[j];
                            return sum / (e - s);
                          });
                          const data = smoothed.length === 1 ? [smoothed[0], smoothed[0]] : smoothed;
                          segments.push({
                            phase,
                            color: info?.color || "#a8c7fa",
                            label: info?.label || phase,
                            data,
                            offset: segStart,
                          });
                          segStart = i;
                        }
                      }

                      // Deduplicated legend entries (same phase may appear multiple times as segments)
                      const legendPhases = new Map<string, { color: string; label: string }>();
                      for (const seg of segments) {
                        if (!legendPhases.has(seg.phase)) {
                          legendPhases.set(seg.phase, { color: seg.color, label: seg.label });
                        }
                      }

                      const totalLen = timeline.length;
                      const globalMax = Math.max(...segments.flatMap((s) => s.data), 1);
                      const W = 400, H = 70, PAD = 4;
                      const plotH = H - PAD * 2;
                      const plotW = W - PAD * 2;
                      const step = plotW / Math.max(totalLen - 1, 1);

                      return (
                        <div className="speed-chart">
                          <div className="speed-chart-legend">
                            {Array.from(legendPhases.entries()).map(([phase, { color, label }]) => (
                              <span key={phase} className="speed-chart-legend-item">
                                <span className="speed-chart-legend-dot" style={{ backgroundColor: color }} />
                                <span style={{ color: phase === offload.phase ? color : "var(--color-faint)" }}>
                                  {label}
                                </span>
                              </span>
                            ))}
                          </div>
                          <svg viewBox={`0 0 ${W} ${H}`} className="speed-chart-svg" preserveAspectRatio="none">
                            <defs>
                              {segments.map((seg, si) => (
                                <linearGradient key={si} id={`sg-${offload.jobId}-${si}`} x1="0" y1="0" x2="0" y2="1">
                                  <stop offset="0%" stopColor={seg.color} stopOpacity={seg.phase === offload.phase ? 0.3 : 0.1} />
                                  <stop offset="100%" stopColor={seg.color} stopOpacity="0.02" />
                                </linearGradient>
                              ))}
                            </defs>
                            {segments.map((seg, si) => {
                              const pts = seg.data.map((v, idx) =>
                                `${PAD + (seg.offset + idx) * step},${PAD + plotH - (v / globalMax) * plotH}`
                              ).join(" ");
                              const areaPts = `${PAD + seg.offset * step},${PAD + plotH} ${pts} ${PAD + (seg.offset + seg.data.length - 1) * step},${PAD + plotH}`;
                              const isLast = si === segments.length - 1;
                              const isActive = seg.phase === offload.phase;
                              return (
                                <g key={si}>
                                  <polyline points={areaPts} fill={`url(#sg-${offload.jobId}-${si})`} stroke="none" vectorEffect="non-scaling-stroke" />
                                  <polyline points={pts} fill="none" stroke={seg.color} strokeWidth={isActive ? "1.5" : "1"} strokeLinejoin="round" vectorEffect="non-scaling-stroke" opacity={isActive ? 1 : 0.5} />
                                  {isLast && seg.data.length > 0 && (
                                    <circle
                                      cx={PAD + (seg.offset + seg.data.length - 1) * step}
                                      cy={PAD + plotH - (seg.data[seg.data.length - 1] / globalMax) * plotH}
                                      r="2.5" fill={seg.color} vectorEffect="non-scaling-stroke"
                                    />
                                  )}
                                </g>
                              );
                            })}
                          </svg>
                          <div className="speed-chart-current">
                            <span className="speed-chart-value">
                              {formatSpeed(offload.currentSpeed)}
                            </span>
                            <span className="speed-chart-label">
                              {t.jobs.speed}
                            </span>
                          </div>
                        </div>
                      );
                    })()}

                    {offload.phaseMessage && (
                      <div className="job-detail-phase-msg">{offload.phaseMessage}</div>
                    )}

                    {/* Source released notice (cascade mode) */}
                    {offload.sourceReleased && (
                      <div className="source-released-notice">
                        <span className="source-released-icon">&#x23CF;</span>
                        {t.jobs.sourceReleased}
                      </div>
                    )}
                  </div>
                )}

                {/* Completion summary */}
                {offload.phase === "Complete" && (
                  <div className="job-complete-summary">
                    <span className="complete-check">&#x2713;</span>
                    {offload.completedFiles} {t.jobs.filesCopiedIn}{" "}
                    {formatDuration(offload.durationSecs || offload.elapsedSecs)}
                    {offload.totalBytes > 0 && (
                      <> &mdash; {formatBytes(offload.totalBytes)} {t.common.total}</>
                    )}
                    {(offload.mhlPaths?.length ?? 0) > 0 && (
                      <span className="mhl-badge">MHL</span>
                    )}
                  </div>
                )}

                {/* Failed summary with recover button */}
                {offload.phase === "Failed" && offload.failedFiles > 0 && (
                  <div className="job-failed-summary">
                    <span className="failed-icon">&#x2717;</span>
                    {offload.failedFiles} {t.jobs.filesFailed}
                    {offload.completedFiles > 0 && (
                      <>, {offload.completedFiles} {t.jobs.filesSucceeded}</>
                    )}
                    <button
                      className="btn-recover btn-sm"
                      onClick={() => handleRecover(offload.jobId)}
                      style={{ marginLeft: 12 }}
                    >
                      {t.common.recover}
                    </button>
                  </div>
                )}

                {/* Error display */}
                {offload.error && (
                  <div className="job-error-msg">{offload.error}</div>
                )}

                {/* Warnings */}
                {offload.warnings.length > 0 && (
                  <div className="job-warnings">
                    {offload.warnings.map((w, i) => (
                      <div key={i} className="job-warning-item">
                        &#x26A0; {w}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            );
          })}

          {/* Historical / DB-only jobs */}
          {visibleHistory.map((job) => {
            const isExpanded = expandedJobId === job.id;
            return (
              <div key={job.id} className="job-card">
                <div className="job-info">
                  <div className="job-header">
                    <input
                      type="checkbox"
                      className="job-checkbox"
                      aria-label={job.name || job.id}
                      checked={selectedJobs.has(job.id)}
                      onChange={() => toggleSelectJob(job.id)}
                    />
                    <button type="button" className="job-name" aria-expanded={isExpanded}
                      onClick={() => setExpandedJobId(isExpanded ? null : job.id)}>
                      {job.name || `Offload ${job.id.slice(0, 8)}…`}
                    </button>
                    <div className="job-header-right">
                      <span className={getStatusBadgeClass(job.status)}>
                        {IS_NAS && job.status === "pending" && job.sourceAvailable === false
                          ? t.common.nasWaitingForSource : translateStatus(job.status, t)}
                      </span>
                      {IS_NAS && isJobPaused(job.status) ? (
                        <button className="btn-recover btn-sm" onClick={() => handleResumePaused(job.id)}>{t.jobs.resume}</button>
                      ) : (job.status === "pending" || job.status === "failed" || isJobActive(job.status) || isJobPaused(job.status) || job.failedTasks > 0 || (IS_NAS && job.status === "error")) &&
                        job.status !== "completed" && job.status !== "terminated" && (
                        <button className="btn-recover btn-sm" disabled={IS_NAS && job.sourceAvailable === false} onClick={() => handleRecover(job.id)}>{t.common.recover}</button>
                      )}
                      <button
                        className={`job-expand-btn ${isExpanded ? "job-expand-btn--open" : ""}`}
                        onClick={() => setExpandedJobId(isExpanded ? null : job.id)}
                        aria-expanded={isExpanded}
                        title={t.jobs.details}
                      >
                        <svg width="14" height="14" viewBox="0 0 14 14" fill="none">
                          <path d="M4 5.5L7 8.5L10 5.5" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round"/>
                        </svg>
                      </button>
                    </div>
                  </div>
                  <div className="job-details">
                    <span className="job-source" title={job.sourcePath}>
                      {job.sourcePath}
                    </span>
                    <span className="job-stats">
                      {job.completedTasks}/{job.totalTasks} {t.common.files}
                      {" \u00B7 "}
                      {formatBytes(job.copiedBytes)} /{" "}
                      {formatBytes(job.totalBytes)}
                    </span>
                  </div>
                </div>
                <div className="job-progress">
                  <div
                    className="progress-bar"
                    style={{
                      width: `${job.progressPercent}%`,
                      backgroundColor: getStatusColor(job.status),
                    }}
                  />
                </div>

                {/* Expandable detail panel */}
                {isExpanded && (
                  <div className="job-detail-panel">
                    <div className="job-detail-grid">
                      <NasDestinations destinations={job.nasDestinations} />
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.jobs.sourceCard}</span>
                        <span className="job-detail-value job-detail-file" title={job.sourcePath}>
                          {job.sourcePath}
                        </span>
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.reports.colStatus}</span>
                        <span className="job-detail-value">
                          {translateStatus(job.status, t)}
                        </span>
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.reports.colFiles}</span>
                        <span className="job-detail-value">
                          {job.completedTasks} / {job.totalTasks}
                        </span>
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.reports.colSize}</span>
                        <span className="job-detail-value">
                          {formatBytes(job.copiedBytes)} / {formatBytes(job.totalBytes)}
                        </span>
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.jobs.failed}</span>
                        <span className="job-detail-value" style={job.failedTasks > 0 ? { color: "var(--color-danger)" } : undefined}>
                          {job.failedTasks}
                        </span>
                      </div>
                      <div className="job-detail-item">
                        <span className="job-detail-label">{t.common.total}</span>
                        <span className="job-detail-value">
                          {job.progressPercent.toFixed(1)}%
                        </span>
                      </div>
                    </div>
                  </div>
                )}

                {job.nasError && <div className="job-error-msg">{job.nasError}</div>}

                {isExpanded && <div className="job-actions">
                  {job.failedTasks > 0 && (
                    <span className="failed-badge">{job.failedTasks} {t.jobs.failed}</span>
                  )}
                  {(job.status === "completed" || job.status === "failed" || job.status === "terminated" ||
                    job.status === "completed_with_errors" || (IS_NAS && job.status === "error")) && (
                    <>
                      <button
                        className="btn-rerun btn-sm"
                        onClick={() => handleRerun(job.id)}
                        title={t.jobs.rerun}
                      >
                        {t.jobs.rerun}
                      </button>
                      <button
                        className="btn-save-preset btn-sm"
                        onClick={() => handleSaveAsPreset(job.id, job.name)}
                        title={t.jobs.saveAsPreset}
                      >
                        {t.jobs.saveAsPreset}
                      </button>
                    </>
                  )}
                  <button
                    className="btn-delete"
                    disabled={IS_NAS}
                    onClick={() => handleDeleteConfirm(job.id)}
                    title={t.common.delete}
                  >
                    {t.common.delete}
                  </button>
                </div>}
              </div>
            );
          })}
        </div>
      )}

      {/* Terminate Confirmation Dialog */}
      {showTerminateConfirm && (
        <div className="confirm-overlay" onClick={() => setShowTerminateConfirm(false)}>
          <div className="confirm-dialog" onClick={(e) => e.stopPropagation()}>
            <h3>{t.jobs.confirmTerminate}</h3>
            <p>
              {Array.isArray(terminateTarget)
                ? t.jobs.confirmTerminateBatchMsg
                : t.jobs.confirmTerminateMsg}
            </p>
            <div className="confirm-actions">
              <button className="btn-secondary" onClick={() => setShowTerminateConfirm(false)}>
                {t.common.cancel}
              </button>
              <button className="btn-confirm-terminate" onClick={handleTerminateExecute}>
                {t.jobs.terminateBtn}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Delete Confirmation Dialog */}
      {showDeleteConfirm && (
        <div className="confirm-overlay" onClick={() => setShowDeleteConfirm(false)}>
          <div className="confirm-dialog" onClick={(e) => e.stopPropagation()}>
            <h3>{t.jobs.confirmDelete}</h3>
            <p>
              {Array.isArray(deleteTarget)
                ? t.jobs.confirmDeleteBatchMsg
                : t.jobs.confirmDeleteMsg}
            </p>
            <div className="confirm-actions">
              <button className="btn-secondary" onClick={() => setShowDeleteConfirm(false)}>
                {t.common.cancel}
              </button>
              <button className="btn-confirm-delete" onClick={handleDeleteExecute}>
                {t.jobs.deleteBtn}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Toast notification */}
      {toast && (
        <div className="toast-notification">{toast}</div>
      )}
    </div>
  );
}
