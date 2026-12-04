export interface NasDownload {
  fileName: string;
  content: string;
  mimeType: string;
  encoding?: "base64";
}

/** Download the file returned by the authenticated NAS service. */
export function downloadedFileName(result: string | NasDownload): string {
  if (typeof result === "string") return result;

  const payload = result.encoding === "base64"
    ? Uint8Array.from(atob(result.content), (char) => char.charCodeAt(0))
    : result.content;
  const url = URL.createObjectURL(new Blob([payload], { type: result.mimeType }));
  const link = document.createElement("a");
  link.href = url;
  link.download = result.fileName;
  document.body.appendChild(link);
  try {
    link.click();
  } finally {
    link.remove();
    // Allow WebKit and Chromium to consume the object URL before releasing it.
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
  return result.fileName;
}
