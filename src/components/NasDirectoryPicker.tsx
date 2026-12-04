import { useEffect, useRef, useState, useSyncExternalStore, type FormEvent, type ReactNode } from "react";
import { useI18n } from "../i18n";
import {
  connectNas,
  currentNasPicker,
  finishNasPicker,
  IS_NAS,
  isNasConnected,
  listNasDirectory,
  nasRootPath,
  NasRequestError,
  subscribeNasPicker,
  subscribeNasSession,
  type NasDirectory,
  type NasPickerRequest,
} from "../utils/nasTransport";
import "./NasDirectoryPicker.css";

function NasDialog({ title, small, onCancel, children }: {
  title: string;
  small?: boolean;
  onCancel?: () => void;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    dialog?.showModal();
    return () => dialog?.close();
  }, []);

  return (
    <dialog ref={ref} className={`dialog nas-runtime-dialog${small ? " dialog--sm" : ""}`}
      aria-label={title} onCancel={(event) => { event.preventDefault(); onCancel?.(); }}>
      <div className="dialog-header"><h3>{title}</h3></div>
      {children}
    </dialog>
  );
}

function NasSignIn() {
  const { t } = useI18n();
  const [token, setToken] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const request = useRef<AbortController | null>(null);

  useEffect(() => () => request.current?.abort(), []);

  async function onSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (request.current || !token.trim()) return;
    const controller = new AbortController();
    request.current = controller;
    setBusy(true);
    setError(null);
    try {
      await connectNas(token.trim(), controller.signal);
    } catch (error) {
      if (!controller.signal.aborted) {
        setError(error instanceof NasRequestError && error.status === 401 ? t.nas.tokenRejected : t.nas.connectionError);
      }
    } finally {
      request.current = null;
      if (!controller.signal.aborted) setBusy(false);
    }
  }

  return (
    <NasDialog title={t.nas.connect} small>
      <form onSubmit={onSubmit}>
        <div className="dialog-body">
          <div className="form-group">
            <label htmlFor="nas-token">{t.nas.token}</label>
            <input id="nas-token" type="password" value={token} autoComplete="current-password"
              onChange={(event) => setToken(event.currentTarget.value)} disabled={busy} required />
          </div>
          {error && <p className="error-banner" role="alert">{error}</p>}
        </div>
        <div className="dialog-footer">
          <button className="btn-primary" type="submit" disabled={busy || !token.trim()}>
            {busy ? t.common.loading : t.nas.connect}
          </button>
        </div>
      </form>
    </NasDialog>
  );
}

function NasDirectoryPicker({ request }: { request: NasPickerRequest }) {
  const { t } = useI18n();
  const { role, options } = request;
  const root = nasRootPath(role);
  const [path, setPath] = useState(() =>
    options.startPath?.startsWith(root + "/") ? options.startPath.slice(root.length + 1) : "",
  );
  const [directory, setDirectory] = useState<NasDirectory | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    listNasDirectory(role, path, options.extensions, controller.signal).then((listing) => {
      if (!controller.signal.aborted) setDirectory(listing);
    }).catch((error) => {
      if (!controller.signal.aborted) {
        setError(error instanceof Error && error.message ? error.message : t.nas.connectionError);
      }
    });
    return () => controller.abort();
  }, [role, path, options.extensions, retry, t.nas.connectionError]);

  function navigate(next: string) {
    setError(null);
    setDirectory(null);
    setPath(next);
  }

  const asPath = (relative: string) => relative ? root + "/" + relative : root;
  const filesOnly = Boolean(options.extensions?.length);
  const chooseFolder = !filesOnly && Boolean(directory) && (role === "destination" || Boolean(path));
  const files = filesOnly ? (directory?.files ?? []) : [];
  const title = options.title || (filesOnly ? t.nas.selectFile : t.nas.selectDirectory);

  return (
    <NasDialog title={title} onCancel={() => finishNasPicker(null)}>
      <div className="dialog-body">
        <div className="nas-picker-location">
          <button type="button" className="btn-secondary" disabled={directory?.parent == null}
            onClick={() => { if (directory?.parent != null) navigate(directory.parent); }}>
            {t.nas.parentDirectory}
          </button>
          <code>{asPath(path)}</code>
        </div>
        {error && <div className="error-banner" role="alert">
          <span>{error}</span>
          <button type="button" onClick={() => { setError(null); setRetry((value) => value + 1); }}>{t.nas.retry}</button>
        </div>}
        {!directory && !error && <p role="status">{t.common.loading}</p>}
        {directory && directory.directories.length === 0 && files.length === 0 && <p>{t.nas.emptyDirectory}</p>}
        <ul className="nas-picker-entries">
          {directory?.directories.map((entry) => (
            <li key={entry.path}>
              <button type="button" className="btn-secondary" onClick={() => navigate(entry.path)}>
                {entry.name}
              </button>
            </li>
          ))}
          {files.map((entry) => (
            <li key={entry.path}>
              <button type="button" className="btn-secondary" onClick={() => finishNasPicker(asPath(entry.path))}>
                {entry.name}
              </button>
            </li>
          ))}
        </ul>
      </div>
      <div className="dialog-footer">
        <button type="button" className="btn-secondary" onClick={() => finishNasPicker(null)}>
          {t.common.cancel}
        </button>
        {!filesOnly && <button type="button" className="btn-primary" disabled={!chooseFolder}
          onClick={() => finishNasPicker(asPath(path))}>
          {t.nas.useDirectory}
        </button>}
      </div>
    </NasDialog>
  );
}

function ConnectedNasWorkspace({ children }: { children: ReactNode }) {
  const connected = useSyncExternalStore(subscribeNasSession, isNasConnected);
  const request = useSyncExternalStore(subscribeNasPicker, currentNasPicker);
  if (!connected) return <div className="app"><NasSignIn /></div>;

  return <>{children}{request && <NasDirectoryPicker request={request} />}</>;
}

export function NasWorkspace({ children }: { children: ReactNode }) {
  return IS_NAS ? <ConnectedNasWorkspace>{children}</ConnectedNasWorkspace> : children;
}
