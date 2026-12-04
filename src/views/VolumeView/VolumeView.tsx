import { useCallback, useEffect, useRef, useState } from "react";
import { useI18n } from "../../i18n";
import type { CommandResult, VolumeInfoResponse } from "../../types";
import { safeInvoke, IS_NAS, pickNasPath } from "../../utils/tauriCompat";
import "./VolumeView.css";

function formatBytes(bytes: number): string {
  if (bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const index = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  return `${Number((bytes / 1024 ** index).toFixed(1))} ${units[index]}`;
}

const devicePaths: Record<string, string> = {
  SSD: "M4 6h16v12H4z M7 10l2 2-2 2 M12 14h4",
  SD: "M6 3h8l5 5v13H6z M9 6v4 M12 6v4 M15 8v2",
  HDD: "M5 4h14v16H5z M14.6 12.4a4 4 0 1 0-3.2 2 M16 16l-4-4",
  RAID: "M3 5h8v14H3z M13 5h8v14h-8z M6 9h2 M16 9h2 M6 15h2 M16 15h2",
  Network: "M12 3a9 9 0 1 0 0 18a9 9 0 0 0 0-18z M3 12h18 M12 3c-5 5-5 13 0 18 5-5 5-13 0-18z",
};

function DeviceIcon({ type }: { type: string }) {
  return (
    <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor"
      strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d={devicePaths[type] ?? "M3 6h18v12H3z M6 10h7 M6 14h3 M17 14h1"} />
    </svg>
  );
}

function VolumeCard({ volume, onOpen }: {
  volume: VolumeInfoResponse;
  onOpen: (path: string) => void;
}) {
  const { t } = useI18n();
  const hasCapacity = volume.totalBytes > 0;
  const warning = hasCapacity && volume.isMounted && (
    volume.isCritical ? t.volumes.critical : volume.isLow ? t.volumes.low : null
  );
  const tone = !volume.isMounted ? "unmounted"
    : warning && volume.isCritical ? "critical"
    : warning || (hasCapacity && volume.usagePercent > 80) ? "low" : "";
  const openLabel = `${t.volumes.openVolume} · ${volume.mountPoint}`;
  const canCopy = !IS_NAS || volume.mountPoint === "/cards" || volume.mountPoint.startsWith("/cards/");
  const quickCopy = async () => {
    const mountPoint = IS_NAS
      ? await pickNasPath("source", { title: t.volumes.quickCopy, startPath: volume.mountPoint })
      : volume.mountPoint;
    if (mountPoint) {
      window.dispatchEvent(new CustomEvent("dit-quick-copy", { detail: { mountPoint } }));
    }
  };

  return (
    <article className={`volume-card ${tone}`}>
      <header className="volume-card-heading">
        <span className="volume-device"><DeviceIcon type={volume.deviceType} /></span>
        <div className="volume-identity">
          <h3 className="volume-name" title={volume.name}>{volume.name}</h3>
          <span className="volume-type">{[volume.deviceType, volume.fileSystem].filter(Boolean).join(" · ")}</span>
        </div>
      </header>
      <div className="volume-path-line">
        {volume.isMounted ? (
          <button type="button" className="volume-open" onClick={() => onOpen(volume.mountPoint)}
            aria-label={openLabel} title={openLabel}>
            <span className="volume-path">{volume.mountPoint}</span>
            <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path d="M4 12l8-8M5 4h7v7" stroke="currentColor" strokeWidth="1.5" />
            </svg>
          </button>
        ) : <span className="volume-path" title={volume.mountPoint}>{volume.mountPoint}</span>}
      </div>

      <div className="volume-capacity">
        {hasCapacity ? (
          <>
            <div className="volume-reading">
              <strong>{formatBytes(volume.availableBytes)}</strong>
              <span>{t.common.free}</span>
              {warning && <span className="warning-badge">{warning}</span>}
            </div>
            <div className="volume-bar" role="meter" aria-label={`${volume.name} · ${t.common.used}`}
              aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(volume.usagePercent)}>
              <span style={{ width: `${volume.usagePercent}%` }} />
            </div>
            <div className="volume-measurements">
              <span>{Math.round(volume.usagePercent)}% {t.common.used}</span>
              <span>{t.common.total} {formatBytes(volume.totalBytes)}</span>
            </div>
          </>
        ) : <span className="volume-capacity-unknown">{t.volumes.unknownCapacity}</span>}
      </div>

      <footer className="volume-actions">
        {volume.isMounted ? (
          <button type="button" className="btn-quick-copy"
            aria-label={`${t.volumes.quickCopy} · ${volume.name}`}
            disabled={!canCopy}
            onClick={() => void quickCopy()}>
            {t.volumes.quickCopy}<span aria-hidden="true">→</span>
          </button>
        ) : <span className="volume-offline">{t.volumes.unmounted}</span>}
      </footer>
    </article>
  );
}

export function VolumeView() {
  const { t } = useI18n();
  const [volumes, setVolumes] = useState<VolumeInfoResponse[] | null>(null);
  const [scanning, setScanning] = useState(true);
  const [scanError, setScanError] = useState<string | null>(null);
  const [openError, setOpenError] = useState<{ path: string; message: string } | null>(null);
  const scanInFlight = useRef(false);

  const loadVolumes = useCallback(async (foreground: boolean) => {
    if (foreground) setScanning(true);
    if (scanInFlight.current) return;
    scanInFlight.current = true;
    try {
      const result = await safeInvoke<CommandResult<VolumeInfoResponse[]>>("list_volumes");
      if (!result.success || !result.data) throw new Error(result.error ?? "");
      setVolumes(result.data);
      setScanError(null);
    } catch (error) {
      setScanError(error instanceof Error ? error.message : String(error));
    } finally {
      scanInFlight.current = false;
      setScanning(false);
    }
  }, []);

  useEffect(() => {
    void loadVolumes(true);
    const interval = window.setInterval(() => void loadVolumes(false), 5000);
    return () => window.clearInterval(interval);
  }, [loadVolumes]);

  const openVolume = async (path: string) => {
    setOpenError(null);
    try {
      if (IS_NAS) {
        const role = path === "/cards" || path.startsWith("/cards/") ? "source" : "destination";
        await pickNasPath(role, { title: t.common.browse, startPath: path });
        return;
      }
      const result = await safeInvoke<CommandResult<boolean>>("reveal_in_finder", { path });
      if (!result.success) throw new Error(result.error ?? "");
    } catch (error) {
      setOpenError({ path, message: error instanceof Error ? error.message : String(error) });
    }
  };

  const mountedCount = volumes?.filter(volume => volume.isMounted).length ?? 0;
  const offlineCount = (volumes?.length ?? 0) - mountedCount;

  return (
    <section className="volume-view" aria-labelledby="volumes-heading">
      <div className="view-header">
        <div>
          <h2 id="volumes-heading">{t.volumes.title}</h2>
          {volumes && volumes.length > 0 && (
            <div className="volume-summary">
              <span>{mountedCount} {t.volumes.mounted}</span>
              {offlineCount > 0 && <span>{offlineCount} {t.volumes.unmounted}</span>}
            </div>
          )}
        </div>
        <button type="button" className="btn-secondary volume-refresh" onClick={() => void loadVolumes(true)} disabled={scanning}>
          <svg width="15" height="15" viewBox="0 0 20 20" fill="none" aria-hidden="true">
            <path d="M16.4 7.5a6.8 6.8 0 1 0 .1 4.6M16.5 3.5v4.3h-4.3" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
          </svg>
          {scanning ? t.volumes.scanning : t.volumes.refresh}
        </button>
      </div>

      {scanError !== null && (
        <div className="volume-notice" role="alert">
          <strong>{t.volumes.scanFailed}</strong>
          {volumes && volumes.length > 0 && <span>{t.volumes.lastScan}</span>}
          {scanError && <span>{scanError}</span>}
        </div>
      )}
      {openError && (
        <div className="volume-notice" role="alert">
          <strong>{t.volumes.openFailed}</strong>
          <span>{openError.path}</span>
          {openError.message && <span>{openError.message}</span>}
        </div>
      )}

      {volumes && volumes.length > 0 ? (
        <div className="volumes-grid">
          {volumes.map(volume => <VolumeCard key={volume.id} volume={volume} onOpen={openVolume} />)}
        </div>
      ) : scanError === null && (
        <div className="empty-state volume-empty" role="status">
          <DeviceIcon type="Unknown" />
          {volumes === null ? <h3>{t.volumes.scanning}</h3> : (
            <>
              <h3>{t.volumes.noVolumes}</h3>
              <p>{t.volumes.noVolumesHint}</p>
            </>
          )}
        </div>
      )}
    </section>
  );
}
