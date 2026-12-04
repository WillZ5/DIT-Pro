export const IS_NAS = document.querySelector<HTMLMetaElement>('meta[name="dit-pro-runtime"]')?.content === "nas";

export type NasStorageRole = "source" | "destination";

export interface NasFolderOptions {
  title?: string;
  extensions?: string[];
  startPath?: string;
}

interface NasDirectoryEntry {
  name: string;
  path: string;
}

export interface NasDirectory {
  path: string;
  parent: string | null;
  directories: NasDirectoryEntry[];
  files?: NasDirectoryEntry[];
}

export class NasRequestError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

// Keep credentials in memory, scoped to the current tab. A reload signs out.
let accessToken: string | null = null;
const sessionListeners = new Set<() => void>();

export function isNasConnected(): boolean {
  return accessToken !== null;
}

export function subscribeNasSession(listener: () => void): () => void {
  sessionListeners.add(listener);
  return () => { sessionListeners.delete(listener); };
}

function setSession(token: string | null): void {
  accessToken = token;
  if (!token) finishNasPicker(null);
  for (const listener of sessionListeners) listener();
}

async function send<T>(path: string, token: string, request: RequestInit = {}): Promise<T> {
  const headers = new Headers(request.headers);
  headers.set("Authorization", "Bearer " + token);
  const response = await fetch(path, { ...request, headers, credentials: "same-origin", cache: "no-store", redirect: "error" });
  if (response.status === 401 && accessToken === token) setSession(null);
  const data: unknown = await response.json().catch(() => null);
  if (!response.ok || data === null) {
    const detail = typeof data === "object" && data && "error" in data && typeof data.error === "string"
      ? data.error
      : response.statusText;
    throw new NasRequestError(response.status, detail);
  }
  return data as T;
}

async function sendAuthenticated<T>(path: string, request?: RequestInit): Promise<T> {
  if (!accessToken) throw new NasRequestError(401, "Access token required.");
  return send<T>(path, accessToken, request);
}

export async function connectNas(token: string, signal?: AbortSignal): Promise<void> {
  await send("/api/console", token, { signal });
  if (!signal?.aborted) setSession(token);
}

export function invokeNas<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  return sendAuthenticated<T>("/api/desktop", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ command, args: args ?? {} }),
  });
}

export function listNasDirectory(
  role: NasStorageRole,
  path: string,
  extensions?: string[],
  signal?: AbortSignal,
): Promise<NasDirectory> {
  const query = new URLSearchParams({ role, path });
  if (extensions?.length) query.set("extensions", extensions.join(","));
  return sendAuthenticated<NasDirectory>("/api/directories?" + query, { signal });
}

export function nasRootPath(role: NasStorageRole): string {
  return role === "source" ? "/cards" : "/archive";
}

export interface NasPickerRequest {
  role: NasStorageRole;
  options: NasFolderOptions;
  resolve: (path: string | null) => void;
}

let pickerRequest: NasPickerRequest | null = null;
const pickerListeners = new Set<() => void>();

export function currentNasPicker(): NasPickerRequest | null {
  return pickerRequest;
}

export function subscribeNasPicker(listener: () => void): () => void {
  pickerListeners.add(listener);
  return () => { pickerListeners.delete(listener); };
}

export function finishNasPicker(path: string | null): void {
  if (!pickerRequest) return;
  const request = pickerRequest;
  pickerRequest = null;
  for (const listener of pickerListeners) listener();
  request.resolve(path);
}

export function pickNasPath(role: NasStorageRole, options: NasFolderOptions = {}): Promise<string | null> {
  if (!IS_NAS || !isNasConnected()) return Promise.resolve(null);
  finishNasPicker(null);
  return new Promise((resolve) => {
    pickerRequest = { role, options, resolve };
    for (const listener of pickerListeners) listener();
  });
}
