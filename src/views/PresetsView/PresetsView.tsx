import { useState, useEffect, useCallback } from "react";
import { safeInvoke, IS_NAS, pickNasPath } from "../../utils/tauriCompat";
import { useI18n } from "../../i18n";
import type { CommandResult, ProxyFormat, WorkflowPreset } from "../../types";

const ALGO_OPTIONS = [
  { id: "XXH64", label: "XXH64" },
  { id: "XXH3", label: "XXH3" },
  { id: "XXH128", label: "XXH128" },
  { id: "SHA256", label: "SHA-256" },
  { id: "MD5", label: "MD5" },
];

const BUFFER_OPTIONS = [
  { value: 1048576, label: "1 MB" },
  { value: 2097152, label: "2 MB" },
  { value: 4194304, label: "4 MB" },
  { value: 8388608, label: "8 MB" },
  { value: 16777216, label: "16 MB" },
];

function emptyPreset(): WorkflowPreset {
  return {
    id: "",
    name: "",
    description: "",
    hashAlgorithms: ["XXH64", "SHA256"],
    generateProxies: false,
    proxyConfig: { format: "H264", width: 1920, burnTimecode: true, crf: 24 },
    autoExportReport: false,
    sourceVerify: true,
    postVerify: true,
    generateMhl: true,
    bufferSize: 4194304,
    maxRetries: 3,
    cascade: false,
    defaultDestPaths: [],
    createdAt: "",
    updatedAt: "",
  };
}

export function PresetsView() {
  const { t } = useI18n();
  const [presets, setPresets] = useState<WorkflowPreset[]>([]);
  const [editing, setEditing] = useState<WorkflowPreset | null>(null);
  const [isNew, setIsNew] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadPresets = useCallback(async () => {
    try {
      const result = await safeInvoke<CommandResult<WorkflowPreset[]>>("list_presets");
      if (result.success && result.data) {
        setPresets(result.data);
      }
    } catch (err) {
      console.error("Failed to load presets:", err);
    }
  }, []);

  useEffect(() => {
    loadPresets();
  }, [loadPresets]);

  const handleNew = () => {
    setEditing(emptyPreset());
    setIsNew(true);
    setError(null);
  };

  const handleEdit = (preset: WorkflowPreset) => {
    setEditing({
      ...emptyPreset(),
      ...preset,
      proxyConfig: preset.proxyConfig || emptyPreset().proxyConfig,
    });
    setIsNew(false);
    setError(null);
  };

  const handleCancel = () => {
    setEditing(null);
    setIsNew(false);
    setError(null);
  };

  const handleSave = async () => {
    if (!editing || !editing.name.trim()) {
      setError(t.presets.presetNameRequired);
      return;
    }
    setSaving(true);
    setError(null);

    try {
      const cmd = isNew ? "create_preset" : "update_preset";
      const result = await safeInvoke<CommandResult<WorkflowPreset>>(cmd, {
        presetData: editing,
      });
      if (result.success) {
        await loadPresets();
        setEditing(null);
        setIsNew(false);
      } else {
        setError(result.error || "Failed to save preset");
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async (presetId: string) => {
    try {
      const result = await safeInvoke<CommandResult<boolean>>("delete_preset", {
        presetId,
      });
      if (result.success) {
        await loadPresets();
        if (editing?.id === presetId) {
          setEditing(null);
          setIsNew(false);
        }
      } else {
        setError(result.error || "Failed to delete preset");
      }
    } catch (err) {
      setError(String(err));
    }
  };

  const handleDuplicate = (preset: WorkflowPreset) => {
    setEditing({
      ...emptyPreset(),
      ...preset,
      id: "",
      name: `${preset.name} (Copy)`,
      proxyConfig: preset.proxyConfig || emptyPreset().proxyConfig,
      createdAt: "",
      updatedAt: "",
    });
    setIsNew(true);
    setError(null);
  };

  const toggleAlgo = (algoId: string) => {
    if (!editing) return;
    const current = editing.hashAlgorithms;
    const next = current.includes(algoId)
      ? current.filter((a) => a !== algoId)
      : [...current, algoId];
    if (next.length === 0) return;
    setEditing({ ...editing, hashAlgorithms: next });
  };

  const updateField = <K extends keyof WorkflowPreset>(
    key: K,
    value: WorkflowPreset[K]
  ) => {
    if (!editing) return;
    setEditing({ ...editing, [key]: value });
  };

  const updateProxyField = <K extends keyof WorkflowPreset["proxyConfig"]>(
    key: K,
    value: WorkflowPreset["proxyConfig"][K]
  ) => {
    if (!editing) return;
    const proxyConfig = editing.proxyConfig || {
      format: "H264" as ProxyFormat,
      width: 1920,
      burnTimecode: true,
      crf: 24,
    };
    setEditing({
      ...editing,
      proxyConfig: { ...proxyConfig, [key]: value },
    });
  };

  return (
    <div className="settings-view">
      <div className="view-header">
        <h2>{t.presets.title}</h2>
        <div className="settings-actions">
          <button className="btn-primary" onClick={handleNew}>
            {t.presets.newPreset}
          </button>
        </div>
      </div>

      {error && (
        <div className="error-banner">
          <span>{error}</span>
          <button onClick={() => setError(null)}>{t.common.dismiss}</button>
        </div>
      )}

      <div className={`presets-layout${editing ? " is-editing" : ""}`}>
        {/* Preset List */}
        <div className="preset-list">
          {presets.length === 0 ? (
            <div className="empty-state">
              <p>{t.presets.noPresets}</p>
            </div>
          ) : (
            presets.map((p) => (
              <div
                key={p.id}
                className={`preset-card ${editing?.id === p.id ? "preset-card--active" : ""}`}
                onClick={() => handleEdit(p)}
              >
                <div className="preset-card-header">
                  <button className="preset-card-name" onClick={(event) => { event.stopPropagation(); handleEdit(p); }}>{p.name}</button>
                  <div className="preset-card-badges">
                    {p.cascade && (
                      <span className="preset-badge preset-badge--cascade">
                        {t.presets.cascade}
                      </span>
                    )}
                    {p.generateMhl && (
                      <span className="preset-badge preset-badge--mhl">MHL</span>
                    )}
                    {p.generateProxies && (
                      <span className="preset-badge preset-badge--mhl">{t.presets.proxyBadge}</span>
                    )}
                  </div>
                </div>
                {p.description && (
                  <p className="preset-card-desc">{p.description}</p>
                )}
                <div className="preset-card-meta">
                  <span className="preset-card-algos">
                    {p.hashAlgorithms.join(", ")}
                  </span>
                  <span className="preset-card-flags">
                    {[
                      p.sourceVerify && t.presets.srcVerify,
                      p.postVerify && t.presets.postVerifyFlag,
                    ]
                      .filter(Boolean)
                      .join(" \u00B7 ")}
                  </span>
                </div>
                <div className="preset-card-actions">
                  <button
                    className="btn-small"
                    onClick={(e) => {
                      e.stopPropagation();
                      handleDuplicate(p);
                    }}
                  >
                    {t.common.duplicate}
                  </button>
                  <button
                    className="btn-small btn-danger"
                    onClick={(e) => {
                      e.stopPropagation();
                      handleDelete(p.id);
                    }}
                  >
                    {t.common.delete}
                  </button>
                </div>
              </div>
            ))
          )}
        </div>

        {/* Preset Editor */}
        {editing && (
          <div className="preset-editor">
            <h3>{isNew ? t.presets.newTitle : t.presets.editTitle}</h3>
            {IS_NAS && <p className="preset-unavailable-notice">{t.common.nasManagedOptions}</p>}

            <div className="field-row">
              <label className="field-label">{t.presets.name}</label>
              <input
                type="text"
                className="settings-input"
                placeholder={t.presets.namePlaceholder}
                value={editing.name}
                onChange={(e) => updateField("name", e.target.value)}
              />
            </div>

            <div className="field-row">
              <label className="field-label">{t.presets.description}</label>
              <input
                type="text"
                className="settings-input"
                placeholder={t.presets.descPlaceholder}
                value={editing.description}
                onChange={(e) => updateField("description", e.target.value)}
              />
            </div>

            <div className="field-row">
              <label className="field-label">{t.presets.hashAlgorithms}</label>
              <div className="algo-grid algo-grid--compact">
                {ALGO_OPTIONS.map((algo) => (
                  <label
                    key={algo.id}
                    className={`algo-chip ${editing.hashAlgorithms.includes(algo.id) ? "algo-chip--active" : ""}`}
                  >
                    <input
                      type="checkbox"
                      checked={editing.hashAlgorithms.includes(algo.id)}
                      disabled={IS_NAS}
                      onChange={() => toggleAlgo(algo.id)}
                    />
                    <span className="algo-name">{algo.label}</span>
                  </label>
                ))}
              </div>
            </div>

            <div className="preset-toggles">
              <label className="toggle-row">
                <span className="toggle-label">{t.presets.sourceVerification}</span>
                <input
                  type="checkbox"
                  className="toggle-input"
                  checked={editing.sourceVerify}
                  disabled={IS_NAS}
                  onChange={(e) => updateField("sourceVerify", e.target.checked)}
                />
                <span className="toggle-switch" />
              </label>

              <label className="toggle-row">
                <span className="toggle-label">{t.presets.postCopyVerification}</span>
                <input
                  type="checkbox"
                  className="toggle-input"
                  checked={editing.postVerify}
                  disabled={IS_NAS}
                  onChange={(e) => updateField("postVerify", e.target.checked)}
                />
                <span className="toggle-switch" />
              </label>

              <label className="toggle-row">
                <span className="toggle-label">{t.presets.generateAscMhl}</span>
                <input
                  type="checkbox"
                  className="toggle-input"
                  checked={editing.generateMhl}
                  disabled={IS_NAS}
                  onChange={(e) => updateField("generateMhl", e.target.checked)}
                />
                <span className="toggle-switch" />
              </label>

              <label className="toggle-row">
                <span className="toggle-label">{t.presets.cascadingCopy}</span>
                <input
                  type="checkbox"
                  className="toggle-input"
                  checked={editing.cascade}
                  disabled={IS_NAS}
                  onChange={(e) => updateField("cascade", e.target.checked)}
                />
                <span className="toggle-switch" />
              </label>

              <label className="toggle-row">
                <span className="toggle-label">{t.presets.generateProxies}</span>
                <input
                  type="checkbox"
                  className="toggle-input"
                  checked={editing.generateProxies}
                  disabled={IS_NAS}
                  onChange={(e) => updateField("generateProxies", e.target.checked)}
                />
                <span className="toggle-switch" />
              </label>

              <label className="toggle-row">
                <span className="toggle-label">{t.presets.autoExportReport}</span>
                <input
                  type="checkbox"
                  className="toggle-input"
                  checked={editing.autoExportReport}
                  disabled={IS_NAS}
                  onChange={(e) => updateField("autoExportReport", e.target.checked)}
                />
                <span className="toggle-switch" />
              </label>
            </div>

            {editing.generateProxies && (
              <div className="proxy-settings-grid" style={{ marginBottom: 16 }}>
                <div className="proxy-setting-item">
                  <label>{t.presets.proxyFormat}</label>
                  <select
                    value={editing.proxyConfig.format}
                    onChange={(e) => updateProxyField("format", e.target.value as ProxyFormat)}
                  >
                    <option value="H264">H.264 (MP4)</option>
                    <option value="ProResProxy">ProRes Proxy (MOV)</option>
                  </select>
                </div>
                <div className="proxy-setting-item">
                  <label>{t.presets.proxyWidth}</label>
                  <select
                    value={editing.proxyConfig.width}
                    onChange={(e) => updateProxyField("width", Number(e.target.value))}
                  >
                    <option value={1920}>1920</option>
                    <option value={1280}>1280</option>
                    <option value={960}>960</option>
                  </select>
                </div>
                <label className="checkbox-label" style={{ marginTop: 24 }}>
                  <input
                    type="checkbox"
                    checked={editing.proxyConfig.burnTimecode}
                    onChange={(e) => updateProxyField("burnTimecode", e.target.checked)}
                  />
                  {t.presets.proxyBurnTC}
                </label>
              </div>
            )}

            <div className="field-row-inline">
              <div className="field-row">
                <label className="field-label">{t.presets.bufferSize}</label>
                <select
                  className="settings-select"
                  value={editing.bufferSize}
                  disabled={IS_NAS}
                  onChange={(e) =>
                    updateField("bufferSize", Number(e.target.value))
                  }
                >
                  {BUFFER_OPTIONS.map((opt) => (
                    <option key={opt.value} value={opt.value}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </div>
              <div className="field-row">
                <label className="field-label">{t.presets.maxRetries}</label>
                <select
                  className="settings-select"
                  value={editing.maxRetries}
                  disabled={IS_NAS}
                  onChange={(e) =>
                    updateField("maxRetries", Number(e.target.value))
                  }
                >
                  {[0, 1, 2, 3, 5].map((n) => (
                    <option key={n} value={n}>
                      {n}
                    </option>
                  ))}
                </select>
              </div>
            </div>

            <div className="field-row">
              <label className="field-label">{t.presets.defaultDestinations}</label>
              <div className="preset-dest-list">
                {editing.defaultDestPaths.map((p, i) => (
                  <div key={i} className="preset-dest-row">
                    <input type="text" value={p} readOnly className="settings-input" />
                    <button
                      className="btn-remove"
                      onClick={() => {
                        const updated = editing.defaultDestPaths.filter((_: string, idx: number) => idx !== i);
                        updateField("defaultDestPaths", updated);
                      }}
                    >
                      &times;
                    </button>
                  </div>
                ))}
                <button
                  className="btn-secondary btn-sm"
                  onClick={async () => {
                    try {
                      const title = t.presets.defaultDestinations;
                      const selected = IS_NAS
                        ? await pickNasPath("destination", { title })
                        : await (await import("@tauri-apps/plugin-dialog")).open({ directory: true, title });
                      if (typeof selected === "string" && !editing.defaultDestPaths.includes(selected)) {
                        updateField("defaultDestPaths", [...editing.defaultDestPaths, selected]);
                      }
                    } catch (err) {
                      setError(String(err));
                    }
                  }}
                >
                  + {t.presets.addDestination}
                </button>
              </div>
            </div>

            <div className="preset-editor-actions">
              <button className="btn-secondary" onClick={handleCancel}>
                {t.common.cancel}
              </button>
              <button
                className="btn-primary"
                onClick={handleSave}
                disabled={saving}
              >
                {saving ? t.common.saving : isNew ? t.presets.createPreset : t.presets.saveChanges}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
