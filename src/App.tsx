import { useState, useEffect, useRef, type ReactNode } from "react";
import { JobsView } from "./views/JobsView/JobsView";
import { VolumeView } from "./views/VolumeView/VolumeView";
import { ReportView } from "./views/ReportView/ReportView";
import { RushesLogView } from "./views/RushesLogView/RushesLogView";
import { MhlVerifyView } from "./views/MhlVerifyView/MhlVerifyView";
import { PresetsView } from "./views/PresetsView/PresetsView";
import { SettingsView } from "./views/SettingsView/SettingsView";
import { safeInvoke, IS_DEMO, isTauri } from "./utils/tauriCompat";
import { subscribeActiveJobCount } from "./state/activeJobCount";
import { useI18n } from "./i18n";
import type { ViewType, VersionInfo } from "./types";
import brandMark from "../website/dit-pro-negative.svg";
import "./App.css";

// ─── SVG Icon Components ──────────────────────────────────────────────────

function IconJobs() {
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none">
      <rect x="2" y="3" width="14" height="12" rx="2" stroke="currentColor" strokeWidth="1.5" />
      <path d="M2 7h14" stroke="currentColor" strokeWidth="1.5" />
      <path d="M6 7V4" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
      <path d="M12 7V4" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
      <path d="M5.5 10.5h3" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
    </svg>
  );
}

function IconVolumes() {
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none">
      <rect x="2" y="4" width="14" height="10" rx="2" stroke="currentColor" strokeWidth="1.5" />
      <circle cx="13" cy="9" r="1" fill="currentColor" />
      <path d="M5 7h5" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
      <path d="M5 11h3" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
    </svg>
  );
}

function IconPresets() {
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none">
      <path d="M3 4.5h12M3 9h12M3 13.5h12" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
      <circle cx="6" cy="4.5" r="1.5" fill="currentColor" />
      <circle cx="12" cy="9" r="1.5" fill="currentColor" />
      <circle cx="8" cy="13.5" r="1.5" fill="currentColor" />
    </svg>
  );
}

function IconReports() {
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none">
      <rect x="3" y="2" width="12" height="14" rx="1.5" stroke="currentColor" strokeWidth="1.5" />
      <path d="M6 6h6M6 9h6M6 12h3" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
    </svg>
  );
}

function IconRushesLog() {
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none">
      <rect x="2" y="2" width="14" height="14" rx="2" stroke="currentColor" strokeWidth="1.5" />
      <path d="M5 6h8M5 9h6M5 12h4" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
      <circle cx="14" cy="12" r="2" fill="currentColor" />
    </svg>
  );
}

function IconMhlVerify() {
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none">
      <path d="M9 2.5l5 1.8v4.1c0 3.2-1.9 5.7-5 7.1-3.1-1.4-5-3.9-5-7.1V4.3l5-1.8z" stroke="currentColor" strokeWidth="1.5" strokeLinejoin="round" />
      <path d="M6.7 9.1l1.5 1.5 3.2-3.4" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function IconFeedback() {
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none">
      <path d="M3 3h12a1 1 0 011 1v8a1 1 0 01-1 1H6l-3 3V4a1 1 0 011-1z" stroke="currentColor" strokeWidth="1.5" strokeLinejoin="round" />
      <circle cx="6.5" cy="8" r="1" fill="currentColor" />
      <circle cx="9" cy="8" r="1" fill="currentColor" />
      <circle cx="11.5" cy="8" r="1" fill="currentColor" />
    </svg>
  );
}

function IconWebsite() {
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none">
      <circle cx="9" cy="9" r="7" stroke="currentColor" strokeWidth="1.5" />
      <path d="M2 9h14" stroke="currentColor" strokeWidth="1.2" />
      <path d="M9 2c2 2.5 2.5 4.5 2.5 7S11 14.5 9 16" stroke="currentColor" strokeWidth="1.2" />
      <path d="M9 2c-2 2.5-2.5 4.5-2.5 7s.5 4.5 2.5 7" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

function IconSettings() {
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none">
      <circle cx="9" cy="9" r="2.5" stroke="currentColor" strokeWidth="1.5" />
      <path
        d="M9 1.5v2M9 14.5v2M1.5 9h2M14.5 9h2M3.7 3.7l1.4 1.4M12.9 12.9l1.4 1.4M3.7 14.3l1.4-1.4M12.9 5.1l1.4-1.4"
        stroke="currentColor"
        strokeWidth="1.3"
        strokeLinecap="round"
      />
    </svg>
  );
}

function ShellDialog({ title, onClose, children }: {
  title: string;
  onClose?: () => void;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    dialog?.showModal();
    return () => dialog?.close();
  }, []);

  return (
    <dialog ref={ref} aria-label={title} className="dialog-overlay shell-dialog"
      onCancel={(event) => { event.preventDefault(); onClose?.(); }}
      onClick={(event) => { if (event.target === event.currentTarget) onClose?.(); }}>
      {children}
    </dialog>
  );
}

function App() {
  const [currentView, setCurrentView] = useState<ViewType>("jobs");
  const [versionInfo, setVersionInfo] = useState<VersionInfo | null>(null);
  const [showQuitHint, setShowQuitHint] = useState(false);
  const [showAbout, setShowAbout] = useState(false);
  const [showBetaWarning, setShowBetaWarning] = useState(() => {
    return sessionStorage.getItem("dit-beta-dismissed") !== "1";
  });
  const [updateInfo, setUpdateInfo] = useState<import("./types").UpdateCheckResult | null>(null);
  const [showUpdateDialog, setShowUpdateDialog] = useState(false);
  const [activeJobCount, setActiveJobCountState] = useState(0);
  const { t } = useI18n();

  // Sync global active job count into React state for reactive quit dialog
  useEffect(() => {
    return subscribeActiveJobCount(setActiveJobCountState);
  }, []);

  // Listen for quick-copy event from VolumeView → switch to jobs view
  useEffect(() => {
    const handler = () => setCurrentView("jobs");
    window.addEventListener("dit-quick-copy", handler);
    return () => window.removeEventListener("dit-quick-copy", handler);
  }, []);

  const handleFeedback = async () => {
    try {
      if (isTauri()) {
        const { open } = await import("@tauri-apps/plugin-shell");
        await open("https://ditpro.negdims.com/#feedback");
      } else {
        window.open("https://ditpro.negdims.com/#feedback", "_blank");
      }
    } catch (err) {
      console.error("Failed to open feedback URL:", err);
      window.open("https://ditpro.negdims.com/#feedback", "_blank");
    }
  };

  const handleWebsite = async () => {
    try {
      if (isTauri()) {
        const { open } = await import("@tauri-apps/plugin-shell");
        await open("https://ditpro.negdims.com");
      } else {
        window.open("https://ditpro.negdims.com", "_blank");
      }
    } catch (err) {
      console.error("Failed to open website URL:", err);
      window.open("https://ditpro.negdims.com", "_blank");
    }
  };

  const navGroups: { label: string; items: { id: ViewType; label: string; Icon: React.FC }[] }[] = [
    { label: t.nav.workspace, items: [
      { id: "jobs", label: t.nav.jobs, Icon: IconJobs },
      { id: "volumes", label: t.nav.volumes, Icon: IconVolumes },
      { id: "presets", label: t.nav.presets, Icon: IconPresets },
    ] },
    { label: t.nav.delivery, items: [
      { id: "reports", label: t.nav.reports, Icon: IconReports },
      { id: "rushesLog", label: t.nav.rushesLog, Icon: IconRushesLog },
      { id: "mhlVerify", label: t.nav.mhlVerify, Icon: IconMhlVerify },
    ] },
    { label: t.nav.system, items: [
      { id: "settings", label: t.nav.settings, Icon: IconSettings },
    ] },
  ];

  useEffect(() => {
    safeInvoke<VersionInfo>("get_app_version").then(setVersionInfo).catch(console.error);
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    const setup = async () => {
      const { listen } = await import("@tauri-apps/api/event");
      unlisten = await listen("show-about", () => setShowAbout(true));
      if (disposed) unlisten();
    };
    setup();
    return () => { disposed = true; unlisten?.(); };
  }, []);

  // Check for updates on startup (non-blocking)
  useEffect(() => {
    const dismissed = sessionStorage.getItem("dit-update-dismissed");
    safeInvoke<import("./types").UpdateCheckResult>("check_for_update")
      .then((result) => {
        if (result && result.hasUpdate && result.latestVersion !== dismissed) {
          setUpdateInfo(result);
          setShowUpdateDialog(true);
        }
      })
      .catch((err) => console.warn("Update check skipped:", err));
  }, []);

  const handleUpdateClick = async () => {
    if (!updateInfo) return;
    // Always open the website — let the user choose their platform download
    const url = updateInfo.releaseUrl;
    try {
      if (isTauri()) {
        const { open } = await import("@tauri-apps/plugin-shell");
        await open(url);
      } else {
        window.open(url, "_blank");
      }
    } catch {
      window.open(url, "_blank");
    }
  };

  const handleUpdateDismiss = () => {
    if (updateInfo) {
      sessionStorage.setItem("dit-update-dismissed", updateInfo.latestVersion);
    }
    setShowUpdateDialog(false);
    setUpdateInfo(null);
  };

  // Hold ⌘Q to quit — Rust detects hold via menu event timing,
  // frontend just shows/hides the toast via events.
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let unlistenShow: (() => void) | null = null;
    let unlistenHide: (() => void) | null = null;
    const setup = async () => {
      const { listen } = await import("@tauri-apps/api/event");
      unlistenShow = await listen("quit-hint-show", () => setShowQuitHint(true));
      if (disposed) { unlistenShow(); return; }
      unlistenHide = await listen("quit-hint-hide", () => setShowQuitHint(false));
      if (disposed) unlistenHide();
    };
    setup();
    return () => { disposed = true; unlistenShow?.(); unlistenHide?.(); };
  }, []);

  return (
    <div className="app">
      <nav className="sidebar">
        <div className="sidebar-header">
          <div className="brand">
            <img className="brand-icon" src={brandMark} alt="" />
            <div className="brand-text">
              <h1 className="app-title">{t.app.title}</h1>
              <span className="brand-subtitle">{t.app.subtitle}</span>
            </div>
          </div>
        </div>

        <div className="nav-groups">
          {navGroups.map((group) => (
            <section key={group.label} className="nav-group" aria-label={group.label}>
              <h2 className="nav-heading">{group.label}</h2>
              <ul className="nav-list">
                {group.items.map(({ id, label, Icon }) => (
                  <li key={id}>
                    <button className={`nav-item ${currentView === id ? "active" : ""}`}
                      aria-current={currentView === id ? "page" : undefined}
                      aria-label={label} title={label} onClick={() => setCurrentView(id)}>
                      <span className="nav-icon" aria-hidden="true"><Icon /></span>
                      <span className="nav-label">{label}</span>
                    </button>
                  </li>
                ))}
              </ul>
            </section>
          ))}
        </div>

        <div className="sidebar-feedback">
          <button className="nav-item website-btn" aria-label={t.nav.website} title={t.nav.website} onClick={handleWebsite}>
            <span className="nav-icon"><IconWebsite /></span>
            <span className="nav-label">{t.nav.website}</span>
          </button>
          <button className="nav-item feedback-btn" aria-label={t.nav.feedback} title={t.nav.feedback} onClick={handleFeedback}>
            <span className="nav-icon"><IconFeedback /></span>
            <span className="nav-label">{t.nav.feedback}</span>
          </button>
        </div>

        {updateInfo && (
          <div className="sidebar-update">
            <button className="update-available-btn" onClick={handleUpdateClick} title={t.update.download}>
              <span className="update-icon">
                <svg width="16" height="16" viewBox="0 0 16 16" fill="none">
                  <path d="M8 2v8M8 10l-3-3M8 10l3-3" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round"/>
                  <path d="M3 12h10" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round"/>
                </svg>
              </span>
              <span className="update-label">{t.update.newVersion} {updateInfo.latestVersion}</span>
            </button>
            <button className="update-dismiss" onClick={handleUpdateDismiss} aria-label={t.update.dismiss}>×</button>
          </div>
        )}

        <div className="sidebar-footer">
          {IS_DEMO && <span className="demo-badge">{t.app.demo}</span>}
          {versionInfo && versionInfo.channel !== "stable" && versionInfo.channel !== "dev" && (
            <span className={`channel-badge channel-${versionInfo.channel}`}>
              {versionInfo.channel.toUpperCase()}
            </span>
          )}
          <button
            className="version"
            aria-label={t.about.title}
            title={versionInfo?.fullString || ""}
            onClick={() => setShowAbout(true)}
            disabled={!versionInfo}
          >
            v{versionInfo?.fullString?.split("+")[0] || versionInfo?.version || "\u2014"}
          </button>
        </div>
      </nav>

      <main className="main-content">
        {IS_DEMO && (
          <div className="demo-banner">
            {t.app.demoBanner}
          </div>
        )}
        {/* JobsView is always mounted so event listener + active job state
            survives tab switches and language changes. Other views mount on demand. */}
        <div style={{ display: currentView === "jobs" ? "contents" : "none" }}>
          <JobsView />
        </div>
        {currentView === "volumes" && <VolumeView />}
        {currentView === "presets" && <PresetsView />}
        {currentView === "reports" && <ReportView />}
        {currentView === "rushesLog" && <RushesLogView />}
        <div style={{ display: currentView === "mhlVerify" ? "contents" : "none" }}>
          <MhlVerifyView />
        </div>
        {currentView === "settings" && <SettingsView />}
      </main>

      {/* Beta warning dialog — only for non-stable channels */}
      {showBetaWarning && versionInfo && versionInfo.channel !== "stable" && (
        <ShellDialog title={t.betaWarning.title}>
          <div className="dialog dialog--sm" onClick={(e) => e.stopPropagation()}>
            <div className="dialog-header">
              <h3>{t.betaWarning.title}</h3>
            </div>
            <div className="dialog-body">
              <p className="beta-warning-text">{t.betaWarning.message}</p>
            </div>
            <div className="dialog-footer">
              <button
                className="btn-primary"
                onClick={() => {
                  sessionStorage.setItem("dit-beta-dismissed", "1");
                  setShowBetaWarning(false);
                }}
              >
                {t.betaWarning.understand}
              </button>
            </div>
          </div>
        </ShellDialog>
      )}

      {/* Update dialog */}
      {showUpdateDialog && updateInfo && (
        <ShellDialog title={t.update.title} onClose={() => setShowUpdateDialog(false)}>
          <div className="dialog dialog--sm" onClick={(e) => e.stopPropagation()}>
            <div className="dialog-header">
              <h3>{t.update.title}</h3>
              <button className="dialog-close" aria-label={t.common.close} onClick={() => setShowUpdateDialog(false)}>×</button>
            </div>
            <div className="dialog-body">
              <p>
                {t.update.message
                  .replace("{latest}", updateInfo.latestVersion)
                  .replace("{current}", updateInfo.currentVersion)}
              </p>
            </div>
            <div className="dialog-footer">
              <button className="btn-secondary" onClick={handleUpdateDismiss}>
                {t.update.dismiss}
              </button>
              <button className="btn-primary" onClick={handleUpdateClick}>
                {t.update.download}
              </button>
            </div>
          </div>
        </ShellDialog>
      )}

      {/* About dialog */}
      {showAbout && versionInfo && (
        <ShellDialog title={t.about.title} onClose={() => setShowAbout(false)}>
          <div className="dialog dialog--sm" onClick={(e) => e.stopPropagation()}>
            <div className="dialog-header">
              <h3>{t.about.title}</h3>
            </div>
            <div className="dialog-body">
              <table className="about-table">
                <tbody>
                  <tr>
                    <td className="about-label">{t.about.version}</td>
                    <td className="about-value">{versionInfo.fullString}</td>
                  </tr>
                  <tr>
                    <td className="about-label">{t.about.channel}</td>
                    <td className="about-value">
                      <span className={`channel-badge channel-${versionInfo.channel}`}>
                        {versionInfo.channel.toUpperCase()}
                      </span>
                    </td>
                  </tr>
                  {versionInfo.gitHash && (
                    <tr>
                      <td className="about-label">{t.about.gitHash}</td>
                      <td className="about-value"><code>{versionInfo.gitHash}</code></td>
                    </tr>
                  )}
                  {versionInfo.buildTime && (
                    <tr>
                      <td className="about-label">{t.about.buildTime}</td>
                      <td className="about-value">{versionInfo.buildTime}</td>
                    </tr>
                  )}
                  <tr>
                    <td className="about-label">{t.about.system}</td>
                    <td className="about-value">{navigator.platform}</td>
                  </tr>
                </tbody>
              </table>
            </div>
            <div className="dialog-footer">
              <button className="btn-secondary" onClick={() => setShowAbout(false)}>
                {t.about.close}
              </button>
            </div>
          </div>
        </ShellDialog>
      )}

      {/* Hold-to-quit hint toast — Edge-style Cmd+Q behavior */}
      {showQuitHint && (
        <div className="quit-hint-toast">
          <span className="quit-hint-kbd">⌘Q</span>
          <span>{activeJobCount > 0 ? t.app.quitHoldHintActive : t.app.quitHoldHint}</span>
        </div>
      )}
    </div>
  );
}

export default App;
