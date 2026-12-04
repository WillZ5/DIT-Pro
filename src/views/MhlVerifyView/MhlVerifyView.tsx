import { useState } from "react";
import { safeInvoke, isTauri, IS_NAS, pickNasPath, DEMO_MHL_FOLDER, DEMO_MHL_MANIFEST } from "../../utils/tauriCompat";
import { pathBasename } from "../../utils/pathDisplay";
import { useI18n } from "../../i18n";
import type { CommandResult, MhlVerifyOptions, MhlVerifyReport } from "../../types";

function formatDuration(seconds: number): string {
  if (!seconds || seconds < 0.01) return "< 0.01s";
  if (seconds < 1) return `${seconds.toFixed(2)}s`;
  return `${seconds.toFixed(1)}s`;
}

export function MhlVerifyView() {
  const { t } = useI18n();
  const [path, setPath] = useState("");
  const [chainOnly, setChainOnly] = useState(false);
  const [verifyAllGenerations, setVerifyAllGenerations] = useState(false);
  const [generation, setGeneration] = useState("");
  const [verifying, setVerifying] = useState(false);
  const [report, setReport] = useState<MhlVerifyReport | null>(null);
  const [error, setError] = useState<string | null>(null);

  const manifestSelected = /\.mhl$/i.test(path.trim());
  const chainCheck = !manifestSelected && chainOnly;
  const allGenerations = !manifestSelected && !chainCheck && verifyAllGenerations;
  const generationEnabled = !manifestSelected && !chainCheck && !allGenerations;
  const requestedGeneration = generationEnabled && generation !== "" ? Number(generation) : null;
  const invalidGeneration = requestedGeneration !== null && (
    !Number.isInteger(requestedGeneration) || requestedGeneration < 1 || requestedGeneration > 4294967295
  );
  const canVerify = path.trim().length > 0 && !verifying && !invalidGeneration;

  const clearResult = () => {
    setReport(null);
    setError(null);
  };

  const selectPath = async (directory: boolean) => {
    try {
      let selected: string | null;
      if (IS_NAS) {
        selected = await pickNasPath("destination", directory
          ? { title: t.mhlVerify.selectFolder }
          : { title: t.mhlVerify.selectManifest, extensions: ["mhl"] });
      } else if (isTauri()) {
        const { open } = await import("@tauri-apps/plugin-dialog");
        selected = directory
          ? await open({ directory: true, title: t.mhlVerify.selectFolder })
          : await open({ title: t.mhlVerify.selectManifest, filters: [{ name: "ASC MHL", extensions: ["mhl"] }] });
      } else {
        selected = directory ? DEMO_MHL_FOLDER : DEMO_MHL_MANIFEST;
      }
      if (selected) {
        clearResult();
        setPath(selected);
      }
    } catch (err) {
      setError(String(err));
    }
  };

  const handleVerify = async () => {
    if (!canVerify) return;
    setVerifying(true);
    setError(null);
    setReport(null);

    const options: MhlVerifyOptions = {
      chainOnly: chainCheck,
      verifyAllGenerations: allGenerations,
      generation: requestedGeneration,
    };

    try {
      const result = await safeInvoke<CommandResult<MhlVerifyReport>>("verify_mhl_path", {
        path: path.trim(),
        options,
      });
      if (result.success && result.data) {
        setReport(result.data);
      } else {
        setError(result.error || "MHL verification failed");
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setVerifying(false);
    }
  };

  return (
    <div className="settings-view mhl-verify-view">
      <div className="view-header">
        <div>
          <h2>{t.mhlVerify.title}</h2>
          <p className="view-subtitle">{t.mhlVerify.subtitle}</p>
        </div>
        <div className="settings-actions">
          <button className="btn-primary" onClick={handleVerify} disabled={!canVerify}>
            {verifying ? t.mhlVerify.verifying : t.mhlVerify.verify}
          </button>
        </div>
      </div>

      {error && (
        <div className="error-banner" role="alert">
          <span>{error}</span>
          <button onClick={() => setError(null)}>{t.common.dismiss}</button>
        </div>
      )}

      <div className="settings-sections">
        <section className="settings-section" onChange={clearResult}>
          <h3>{t.mhlVerify.pathLabel}</h3>
          <div className="path-selector">
            <input
              type="text"
              aria-label={t.mhlVerify.pathLabel}
              disabled={verifying}
              value={path}
              onChange={(event) => setPath(event.target.value)}
              placeholder={t.mhlVerify.pathPlaceholder}
            />
            <button className="btn-secondary" onClick={() => selectPath(true)} disabled={verifying}>
              {t.mhlVerify.selectFolder}
            </button>
            <button className="btn-secondary" onClick={() => selectPath(false)} disabled={verifying}>
              {t.mhlVerify.selectManifest}
            </button>
          </div>

          <div className="mhl-options-grid">
            <label className="checkbox-label">
              <input
                type="checkbox"
                checked={chainCheck}
                disabled={verifying || manifestSelected}
                onChange={(event) => setChainOnly(event.target.checked)}
              />
              <span>
                {t.mhlVerify.chainOnly}
                <small>{t.mhlVerify.chainOnlyDesc}</small>
              </span>
            </label>
            <label className="checkbox-label">
              <input
                type="checkbox"
                checked={allGenerations}
                onChange={(event) => setVerifyAllGenerations(event.target.checked)}
                disabled={verifying || manifestSelected || chainCheck || generation !== ""}
              />
              <span>
                {t.mhlVerify.verifyAllGenerations}
                <small>{t.mhlVerify.verifyAllGenerationsDesc}</small>
              </span>
            </label>
            <label className="mhl-generation-input">
              <span>{t.mhlVerify.generation}</span>
              <input
                type="number"
                min="1"
                max="4294967295"
                step="1"
                aria-invalid={invalidGeneration || undefined}
                aria-describedby={invalidGeneration ? "mhl-generation-error" : undefined}
                value={generationEnabled ? generation : ""}
                onChange={(event) => setGeneration(event.target.value)}
                placeholder={t.mhlVerify.generationPlaceholder}
                disabled={verifying || !generationEnabled}
              />
            </label>
          </div>
          {invalidGeneration && <p id="mhl-generation-error" role="alert">{t.mhlVerify.generationRange}</p>}
          {manifestSelected && <p>{t.mhlVerify.manifestScope}</p>}
        </section>

        <section className="settings-section" aria-busy={verifying}>
          <h3>{t.mhlVerify.resultTitle}</h3>
          {!report && <p role="status">{verifying ? t.mhlVerify.verifying : t.mhlVerify.emptyResult}</p>}
          {report && (
            <div className="mhl-summary-grid">
              <div className={`mhl-result-card ${report.summary.success ? "mhl-result-card--pass" : "mhl-result-card--fail"}`}>
                <span>{formatDuration(report.summary.durationSecs)}</span>
                <strong role="status">{report.summary.success ? t.mhlVerify.resultPass : t.mhlVerify.resultFail}</strong>
              </div>
              <div className="mhl-result-card">
                <span>{t.mhlVerify.chain}</span>
                <strong>{report.summary.mode === "manifest" ? t.mhlVerify.notChecked : `${report.summary.chainValid}/${report.summary.chainEntries}`}</strong>
                {report.summary.chainEntries > 0 && <small>{report.summary.chainInvalid} {t.mhlVerify.invalid}</small>}
              </div>
              <div className="mhl-result-card">
                <span>{t.mhlVerify.files}</span>
                <strong>{report.summary.chainOnly ? t.mhlVerify.notChecked : `${report.summary.passed}/${report.summary.totalFiles}`}</strong>
                {!report.summary.chainOnly && <small>{report.summary.failed} {t.mhlVerify.failed} · {report.summary.missing} {t.mhlVerify.missing}</small>}
              </div>
              <div className="mhl-result-card">
                <span>{t.mhlVerify.issues}</span>
                <strong>{report.issues.length}</strong>
              </div>
            </div>
          )}

          {report && (
            <div className="mhl-meta-row">
              <span>{t.mhlVerify.selectedPath}: <code>{report.summary.path}</code></span>
              {report.summary.verifiedGenerations.length > 0 && (
                <span>
                  {t.mhlVerify.verifiedGenerations}: {report.summary.verifiedGenerations.join(", ")}
                </span>
              )}
            </div>
          )}
        </section>

        {report && report.chainResults.length > 0 && (
          <section className="settings-section">
            <h3>{t.mhlVerify.chainResults}</h3>
            <div className="report-table-wrap">
              <table className="report-table">
                <thead>
                  <tr>
                    <th>{t.mhlVerify.issueGeneration}</th>
                    <th>{t.mhlVerify.manifest}</th>
                    <th>{t.reports.colStatus}</th>
                  </tr>
                </thead>
                <tbody>
                  {report.chainResults.map((result) => (
                    <tr key={`${result.generation}-${result.manifestPath}`}>
                      <td>{result.generation}</td>
                      <td><code>{pathBasename(result.manifestPath)}</code></td>
                      <td>
                        <span className={`report-status ${result.valid ? "report-status--ok" : "report-status--error"}`}>
                          {result.valid ? t.mhlVerify.valid : t.mhlVerify.invalid}
                        </span>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </section>
        )}

        {report && (
          <section className="settings-section">
            <h3>{t.mhlVerify.issuesTitle}</h3>
            {report.issues.length === 0 ? (
              <div className="empty-state empty-state--compact">
                <p>{t.mhlVerify.noIssues}</p>
              </div>
            ) : (
              <div className="report-table-wrap">
                <table className="report-table">
                  <thead>
                    <tr>
                      <th>{t.mhlVerify.issueKind}</th>
                      <th>{t.mhlVerify.issueGeneration}</th>
                      <th>{t.mhlVerify.issueFile}</th>
                      <th>{t.mhlVerify.issueAlgorithm}</th>
                      <th>{t.mhlVerify.issueMessage}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {report.issues.map((issue, index) => (
                      <tr key={`${issue.kind}-${issue.relPath || issue.manifestPath}-${index}`}>
                        <td>{issue.kind}</td>
                        <td>{issue.generation ?? "--"}</td>
                        <td><code>{issue.relPath || pathBasename(issue.manifestPath || "")}</code></td>
                        <td>{issue.algorithm || "--"}</td>
                        <td>{issue.message}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>
        )}
      </div>
    </div>
  );
}
