import { useState, useEffect, useCallback, useRef } from "react";
import { safeInvoke, isTauri, IS_NAS } from "../../utils/tauriCompat";
import { useI18n, type TranslationKeys } from "../../i18n";
import { pathBasename } from "../../utils/pathDisplay";
import type { CommandResult, DayReport, JobReport, AppSettings, ReportSettings } from "../../types";
import { downloadedFileName, type NasDownload } from "../downloadNasFile";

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

type ReportTarget = { date: string } | { jobId: string };
type ReportFormat = "html" | "txt";

export function ReportView() {
  const { t } = useI18n();
  const [dates, setDates] = useState<string[]>([]);
  const [selectedDate, setSelectedDate] = useState<string | null>(null);
  const [dayReport, setDayReport] = useState<DayReport | null>(null);
  const [jobReport, setJobReport] = useState<JobReport | null>(null);
  const [exporting, setExporting] = useState(false);
  const [formatChoice, setFormatChoice] = useState<{ target: ReportTarget; settings: ReportSettings } | null>(null);
  const formatDialog = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    if (formatChoice) formatDialog.current?.showModal();
  }, [formatChoice]);
  const [error, setError] = useState<string | null>(null);
  const [successMsg, setSuccessMsg] = useState<string | null>(null);
  const [copiedHash, setCopiedHash] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const loadDates = useCallback(async () => {
    try {
      setLoading(true);
      const result = await safeInvoke<CommandResult<string[]>>("get_report_dates");
      if (result.success && result.data) {
        setDates(result.data);
        if (result.data.length > 0) {
          setSelectedDate((prev) => prev ?? result.data![0]);
        }
      }
    } catch (err) {
      console.error("Failed to load report dates:", err);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadDates();
  }, [loadDates]);

  useEffect(() => {
    if (!selectedDate) return;
    (async () => {
      try {
        const result = await safeInvoke<CommandResult<DayReport>>("get_day_report", {
          date: selectedDate,
        });
        if (result.success && result.data) {
          setDayReport(result.data);
          setJobReport(null);
        }
      } catch (err) {
        console.error("Failed to load day report:", err);
      }
    })();
  }, [selectedDate]);

  const handleViewJobDetail = async (jobId: string) => {
    // Toggle: clicking same job's detail button closes it
    if (jobReport && jobReport.summary.jobId === jobId) {
      setJobReport(null);
      return;
    }
    try {
      const result = await safeInvoke<CommandResult<JobReport>>("get_job_report", {
        jobId,
      });
      if (result.success && result.data) {
        setJobReport(result.data);
      }
    } catch (err) {
      setError(String(err));
    }
  };

  const handleCopyHash = (hash: string, cellId: string) => {
    navigator.clipboard.writeText(hash).then(() => {
      setCopiedHash(cellId);
      setTimeout(() => setCopiedHash(null), 1500);
    }).catch(() => {
      // Clipboard API may be unavailable in some webview contexts
      console.warn("Clipboard write failed");
    });
  };

  const writeReport = async (target: ReportTarget, settings: ReportSettings, format: ReportFormat) => {
    setExporting(true);
    try {
      const day = "date" in target;
      const filename = day ? `dit-day-report-${target.date}.${format}` : `dit-job-report-${target.jobId}.${format}`;
      const folder = settings.defaultExportPath;
      let outputPath = filename;
      if (isTauri()) {
        if (folder) {
          const { join } = await import("@tauri-apps/api/path");
          outputPath = await join(folder, filename);
        }
        if (!folder || settings.askPathEachTime) {
          const { save } = await import("@tauri-apps/plugin-dialog");
          const chosen = await save({
            title: t.reports.chooseLocation,
            defaultPath: outputPath,
            filters: [{ name: format.toUpperCase(), extensions: [format] }],
          });
          if (!chosen) return;
          outputPath = chosen;
        }
      } else if (!IS_NAS) {
        outputPath = `${(folder || "/tmp").replace(/\/+$/, "")}/${filename}`;
      }
      const command = day ? "export_day_report" : "export_job_report";
      const result = await safeInvoke<CommandResult<string | NasDownload>>(command, {
        ...target, format, ...(IS_NAS ? {} : { outputPath }),
      });
      if (!result.success || !result.data) throw new Error(result.error || t.reports.exportFailed);
      const name = downloadedFileName(result.data);
      setSuccessMsg(`${IS_NAS ? t.common.downloadStarted : t.reports.reportSavedTo} ${name}`);
    } catch (err) {
      setError(String(err));
    } finally {
      setExporting(false);
    }
  };

  const exportReport = async (target: ReportTarget) => {
    setExporting(true);
    setError(null);
    setSuccessMsg(null);
    try {
      const result = await safeInvoke<CommandResult<AppSettings>>("get_settings");
      if (!result.success || !result.data) throw new Error(result.error || t.reports.exportFailed);
      const settings = result.data.report;
      if (settings.askFormatEachTime) {
        setFormatChoice({ target, settings });
      } else {
        await writeReport(target, settings, settings.exportFormat === "txt" ? "txt" : "html");
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setExporting(false);
    }
  };

  if (loading) {
    return (
      <div className="settings-view">
        <div className="view-header">
          <h2>{t.reports.title}</h2>
        </div>
        <div className="empty-state">
          <p>{t.common.loading}</p>
        </div>
      </div>
    );
  }

  if (dates.length === 0) {
    return (
      <div className="settings-view">
        <div className="view-header">
          <h2>{t.reports.title}</h2>
        </div>
        <div className="empty-state">
          <div className="empty-icon-svg">
            <svg width="48" height="48" viewBox="0 0 48 48" fill="none">
              <rect x="10" y="6" width="28" height="36" rx="3" stroke="currentColor" strokeWidth="2" />
              <path d="M16 16h16M16 22h16M16 28h10" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
            </svg>
          </div>
          <h3>{t.reports.noReports}</h3>
          <p>{t.reports.noReportsHint}</p>
        </div>
      </div>
    );
  }

  return (
    <div className="settings-view">
      <div className="view-header">
        <h2>{t.reports.title}</h2>
        <div className="settings-actions">
          <select
            className="settings-select"
            aria-label={t.rushesLog.selectDate}
            value={selectedDate || ""}
            onChange={(e) => setSelectedDate(e.target.value)}
          >
            {dates.map((d) => (
              <option key={d} value={d}>
                {d}
              </option>
            ))}
          </select>
          <button
            className="btn-primary"
            onClick={() => selectedDate && exportReport({ date: selectedDate })}
            disabled={exporting || !selectedDate}
          >
            {exporting ? t.reports.exporting : t.reports.exportReport}
          </button>
        </div>
      </div>

      {formatChoice && (
        <dialog
          ref={formatDialog}
          className="dialog dialog--sm"
          aria-labelledby="export-format-title"
          onCancel={() => setFormatChoice(null)}
        >
          <div className="dialog-header"><h3 id="export-format-title">{t.reports.chooseFormat}</h3></div>
          <div className="dialog-footer">
            <button className="btn-secondary" onClick={() => setFormatChoice(null)}>{t.common.cancel}</button>
            {(["html", "txt"] as const).map((format) => (
              <button
                key={format}
                className={format === formatChoice.settings.exportFormat ? "btn-primary" : "btn-secondary"}
                onClick={() => {
                  setFormatChoice(null);
                  void writeReport(formatChoice.target, formatChoice.settings, format);
                }}
              >
                {format.toUpperCase()}
              </button>
            ))}
          </div>
        </dialog>
      )}

      {error && (
        <div className="error-banner" role="alert">
          <span>{error}</span>
          <button onClick={() => setError(null)}>{t.common.dismiss}</button>
        </div>
      )}

      {successMsg && (
        <div className="success-banner" role="status">
          <span>{successMsg}</span>
          <button onClick={() => setSuccessMsg(null)}>{t.common.dismiss}</button>
        </div>
      )}

      {dayReport && (
        <div className="settings-sections">
          {/* Day Summary Stats */}
          <section className="settings-section">
            <h3>{t.reports.daySummary} — {dayReport.date}</h3>
            <div className="report-stats">
              <div className="report-stat">
                <span className="report-stat-value">{dayReport.totalJobs}</span>
                <span className="report-stat-label">{t.reports.totalJobs}</span>
              </div>
              <div className="report-stat">
                <span className="report-stat-value">{dayReport.totalFiles}</span>
                <span className="report-stat-label">{t.reports.totalFiles}</span>
              </div>
              <div className="report-stat">
                <span className="report-stat-value">
                  {formatBytes(dayReport.totalBytes)}
                </span>
                <span className="report-stat-label">{t.reports.totalData}</span>
              </div>
              <div className="report-stat">
                <span className="report-stat-value">
                  {dayReport.completedJobs}/{dayReport.totalJobs}
                </span>
                <span className="report-stat-label">{t.reports.completed}</span>
              </div>
            </div>
          </section>

          {/* Job List */}
          <section className="settings-section">
            <h3>{t.reports.jobsTableTitle}</h3>
            <div className="report-table-wrap">
              <table className="report-table">
                <thead>
                  <tr>
                    <th>{t.reports.colName}</th>
                    <th>{t.reports.colStatus}</th>
                    <th>{t.reports.colFiles}</th>
                    <th>{t.reports.colSize}</th>
                    <th>{t.reports.colActions}</th>
                  </tr>
                </thead>
                <tbody>
                  {dayReport.jobs.map((job) => (
                    <tr key={job.jobId}>
                      <td className="report-job-name">{job.jobName}</td>
                      <td>
                        <span
                          className={`report-status ${
                            job.status === "completed"
                              ? "report-status--ok"
                              : job.status === "completed_with_errors" || job.status === "failed" || job.status === "error" || job.status === "terminated"
                                ? "report-status--error"
                                : job.status === "copying" || job.status === "verifying"
                                  ? "report-status--active"
                                  : job.status === "paused"
                                    ? "report-status--paused"
                                    : "report-status--pending"
                          }`}
                        >
                          {translateStatus(job.status, t)}
                        </span>
                      </td>
                      <td>
                        {job.completedFiles}/{job.totalFiles}
                      </td>
                      <td>{formatBytes(job.totalBytes)}</td>
                      <td>
                        <button
                          className="btn-small"
                          onClick={() => handleViewJobDetail(job.jobId)}
                        >
                          {t.reports.detail}
                        </button>
                        <button
                          className="btn-small"
                          onClick={() => exportReport({ jobId: job.jobId })}
                          disabled={exporting}
                        >
                          {t.common.export}
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </section>

          {/* Job Detail */}
          {jobReport && (
            <section className="settings-section" style={{ position: "relative" }}>
              <button className="detail-close-btn" onClick={() => setJobReport(null)} title={t.common.close}>
                &times;
              </button>
              <h3>
                {t.reports.jobDetail} — {jobReport.summary.jobName}
              </h3>
              <div className="report-stats">
                <div className="report-stat">
                  <span className="report-stat-value">
                    {jobReport.summary.totalFiles}
                  </span>
                  <span className="report-stat-label">{t.reports.colFiles}</span>
                </div>
                <div className="report-stat">
                  <span className="report-stat-value">
                    {jobReport.summary.completedFiles}
                  </span>
                  <span className="report-stat-label">{t.reports.completed}</span>
                </div>
                <div className="report-stat">
                  <span className="report-stat-value">
                    {jobReport.summary.failedFiles}
                  </span>
                  <span className="report-stat-label">{t.jobs.failed}</span>
                </div>
                <div className="report-stat">
                  <span className="report-stat-value">
                    {formatBytes(jobReport.summary.totalBytes)}
                  </span>
                  <span className="report-stat-label">{t.common.total}</span>
                </div>
              </div>

              <div className="report-table-wrap">
                {(() => {
                  // Detect which hash algorithms have data (dynamic columns)
                  const hashCols: { key: keyof typeof jobReport.tasks[0]; label: string }[] = [];
                  if (jobReport.tasks.some(t => t.hashXxh64)) hashCols.push({ key: "hashXxh64", label: "XXH64" });
                  if (jobReport.tasks.some(t => t.hashSha256)) hashCols.push({ key: "hashSha256", label: "SHA-256" });
                  if (jobReport.tasks.some(t => t.hashMd5)) hashCols.push({ key: "hashMd5", label: "MD5" });
                  if (jobReport.tasks.some(t => t.hashXxh128)) hashCols.push({ key: "hashXxh128", label: "XXH128" });
                  if (jobReport.tasks.some(t => t.hashXxh3)) hashCols.push({ key: "hashXxh3", label: "XXH3" });
                  return (
                    <table className="report-table report-table--detail">
                      <thead>
                        <tr>
                          <th>{t.reports.colFile}</th>
                          <th>{t.reports.colDestination}</th>
                          <th>{t.reports.colSize}</th>
                          <th>{t.reports.colStatus}</th>
                          {hashCols.map(col => (
                            <th key={col.key}>{col.label}</th>
                          ))}
                        </tr>
                      </thead>
                      <tbody>
                        {jobReport.tasks.map((task, i) => {
                          const srcName = task.sourcePath ? pathBasename(task.sourcePath) : "—";
                          const destName = task.destPath ? pathBasename(task.destPath) : "—";
                          return (
                            <tr key={i}>
                              <td title={task.sourcePath || ""}>{srcName}</td>
                              <td title={task.destPath || ""}>{destName}</td>
                              <td>{formatBytes(task.fileSize)}</td>
                              <td>
                                <span
                                  className={`report-status ${
                                    task.status === "completed"
                                      ? "report-status--ok"
                                      : task.status === "pending" || task.status === "skipped"
                                        ? "report-status--pending"
                                        : task.status === "copying" || task.status === "verifying"
                                          ? "report-status--active"
                                          : task.status === "paused"
                                            ? "report-status--paused"
                                            : "report-status--error"
                                  }`}
                                >
                                  {translateStatus(task.status, t)}
                                </span>
                              </td>
                              {hashCols.map(col => {
                                const hash = task[col.key] as string | null;
                                const cellId = `${i}-${col.key}`;
                                return (
                                  <td key={col.key} className="report-hash">
                                    {hash ? (
                                      <span
                                        className="hash-copy"
                                        onClick={() => handleCopyHash(hash, cellId)}
                                        title={hash}
                                      >
                                        {hash.slice(0, 16)}…
                                        {copiedHash === cellId && (
                                          <span className="hash-copy-toast">{t.common.copiedToClipboard}</span>
                                        )}
                                      </span>
                                    ) : (
                                      "\u2014"
                                    )}
                                  </td>
                                );
                              })}
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  );
                })()}
              </div>
            </section>
          )}
        </div>
      )}
    </div>
  );
}
