const GITHUB_RELEASES = 'https://github.com/WillZ5/DIT-Pro/releases/download/';
const GITHUB_TIMEOUT_MS = 2500;
const MANIFEST_TIMEOUT_MS = 2500;
const INSTALLER_SUFFIXES = { macos: /\.dmg$/i, windows: /\.(exe|msi)$/i, linux: /\.deb$/i };
const COPY = {
  en: {
    openSource: 'Open source',
    official: 'Official release',
    downloadOfficial: 'Download official release',
    backup: 'Backup download',
  },
  zh: {
    openSource: '开源',
    official: '正式版',
    downloadOfficial: '下载正式版',
    backup: '备用下载',
  },
};

function officialTag(value) {
  if (typeof value !== 'string' || !/^v?\d+\.\d+\.\d+(?:\+[\w.-]+)?$/.test(value)) return null;
  return `v${value.replace(/^v/, '')}`;
}

function defaultRelease(targets) {
  const url = targets.macos?.github || targets.windows?.github;
  const tag = officialTag(url?.slice(GITHUB_RELEASES.length).split('/')[0]);
  return tag ? { tag, targets } : null;
}

function installerName(value, platform) {
  if (typeof value !== 'string' || /[/\\?#%]/.test(value)) return null;
  return INSTALLER_SUFFIXES[platform].test(value) ? value : null;
}

function manifestTargets(manifest, tag, platform, fallback) {
  const asset = manifest.assets?.[platform];
  const legacy = platform === 'linux' ? {} : manifest;
  const file = installerName(asset?.name || legacy[`${platform}_asset_name`], platform);
  const sourceFile = installerName(asset?.source_asset_name || legacy[`${platform}_source_asset_name`], platform);
  const releasePath = `${GITHUB_RELEASES}${encodeURIComponent(tag)}/`;
  const sourceUrl = asset?.source_url;
  const trustedSource = typeof sourceUrl === 'string' && sourceUrl.startsWith(releasePath)
    && installerName(sourceUrl.slice(releasePath.length), platform);
  return {
    local: file ? `./software/${encodeURIComponent(file)}` : fallback?.local,
    github: sourceFile ? `${releasePath}${encodeURIComponent(sourceFile)}` : trustedSource ? sourceUrl : fallback?.github,
  };
}

function releaseFromManifest(manifest, fallback) {
  const tag = officialTag(manifest?.tag_name);
  if (!tag || manifest.prerelease === true) return fallback;
  const matchingFallback = fallback?.tag === tag ? fallback.targets : {};
  return {
    tag,
    targets: {
      macos: manifestTargets(manifest, tag, 'macos', matchingFallback.macos),
      windows: manifestTargets(manifest, tag, 'windows', matchingFallback.windows),
      linux: manifestTargets(manifest, tag, 'linux'),
    },
  };
}

async function loadManifest(path) {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), MANIFEST_TIMEOUT_MS);
  try {
    const result = await fetch(path, { cache: 'no-store', signal: controller.signal });
    return result.ok ? await result.json() : null;
  } catch {
    return null;
  } finally {
    clearTimeout(timeout);
  }
}

function prefersWebsiteDownload() {
  const timezone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const languages = [navigator.language, ...(navigator.languages || [])];
  return timezone === 'Asia/Shanghai' || languages.some(language => /^zh-(?:hans-)?cn(?:-|$)/i.test(language));
}

function desktopPlatform() {
  const { platform, userAgent } = navigator;
  const client = `${platform} ${userAgent}`;
  if (/\b(?:Android|CrOS)\b/i.test(client)) return null;
  if (/windows|win32|win64/i.test(client)) return 'windows';
  if (/\blinux\b/i.test(client)) {
    const linuxArchitecture = /\blinux\s+([\w-]+)/i;
    const architecture = platform.match(linuxArchitecture)?.[1] || userAgent.match(linuxArchitecture)?.[1];
    return /^(?:x86_64|amd64)$/i.test(architecture) ? 'linux' : null;
  }
  return 'macos';
}

async function githubIsReachable(url) {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), GITHUB_TIMEOUT_MS);
  try {
    // Check the asset host reached through the release redirect without fetching
    // the installer. GitHub does not expose cross-origin status for these URLs.
    const result = await fetch(url, {
      method: 'HEAD', mode: 'no-cors', redirect: 'follow', cache: 'no-store',
      credentials: 'omit', signal: controller.signal,
    });
    return result.type === 'opaque' || result.ok;
  } catch {
    return false;
  } finally {
    clearTimeout(timeout);
  }
}

function setLink(link, href, local) {
  const url = new URL(href, window.location.href);
  link.href = url.href;
  if (local && url.origin === window.location.origin) {
    link.download = decodeURIComponent(url.pathname.split('/').pop());
    link.removeAttribute('target');
  } else {
    link.removeAttribute('download');
    link.target = '_blank';
  }
}

function startDownload(href, local) {
  const link = document.createElement('a');
  setLink(link, href, local);
  // A same-tab download remains usable after the asynchronous reachability check.
  link.removeAttribute('target');
  document.body.append(link);
  link.click();
  link.remove();
}

function setText(selector, text) {
  document.querySelectorAll(selector).forEach(element => { element.textContent = text; });
}

export async function initDownloads(defaultTargets) {
  const platform = desktopPlatform();
  const useWebsite = prefersWebsiteDownload();
  const fallback = defaultRelease(defaultTargets.stable);
  let release = fallback;
  const links = [...document.querySelectorAll('[data-download-channel]')];
  const downloadRoutes = new WeakMap();

  function render() {
    const locale = document.documentElement.dataset.downloadLanguage || document.documentElement.lang;
    const copy = locale.startsWith('zh') ? COPY.zh : COPY.en;
    const tag = release?.tag || '';
    const targets = release?.targets[platform];
    const linux = release?.targets.linux;

    setText('.hero-eyebrow-text', tag ? `${copy.openSource} · ${tag} · ${copy.official}` : copy.openSource);
    setText('[data-release-version]', tag);
    setText('[data-release-channel-label]', tag ? copy.official : '');
    setText('[data-release-platforms]', linux?.local || linux?.github ? 'macOS · Win · Linux' : 'macOS · Win');
    setText('.final-cta-body', tag ? `${copy.official} ${tag}` : copy.openSource);
    if (tag) document.querySelector('meta[name="ditpro-stable-version"]')?.setAttribute('content', tag);

    for (const link of links) {
      const backup = link.dataset.downloadSource === 'local';
      const local = Boolean(targets?.local) && (backup || useWebsite || !targets.github);
      const href = local ? targets.local : backup ? null : targets?.github;
      link.textContent = backup ? copy.backup : copy.downloadOfficial;
      link.hidden = !href;
      downloadRoutes.delete(link);
      if (!href) continue;
      setLink(link, href, local);
      if (!local && targets.local) downloadRoutes.set(link, targets);
    }
  }

  for (const link of links) {
    link.addEventListener('click', async event => {
      const targets = downloadRoutes.get(link);
      if (!targets || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      event.preventDefault();
      if (link.hasAttribute('aria-busy')) return;
      link.setAttribute('aria-busy', 'true');
      try {
        const github = await githubIsReachable(targets.github);
        startDownload(github ? targets.github : targets.local, !github);
      } finally {
        link.removeAttribute('aria-busy');
      }
    });
  }

  new MutationObserver(render).observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['lang', 'data-download-language'],
  });
  render();

  release = releaseFromManifest(await loadManifest('./software/latest.json'), fallback);
  render();
}
