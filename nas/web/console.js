const copy = {
  zh: {
    title: "转储工作台", token: "访问令牌", connect: "连接工作台", source: "源卡目录", offload: "开始转储",
    hint: "每次转储都写入独立归档目录。离开此页后任务会继续运行。", history: "任务记录", refresh: "刷新",
    empty: "暂无转储记录。", disconnect: "断开工作台", noCards: "未检测到源卡目录", running: "执行中",
    completed: "已完成", failed: "失败", interrupted: "已中断", verify: "复核 MHL", offloadJob: "转储",
    verifyJob: "复核", details: "执行结果", accessError: "访问令牌无效。", networkError: "连接失败，请检查服务地址和网络。",
    queued: "等待执行", waiting_source: "等待原源卡", retry: "重试此任务", waitHint: "重新连接原源卡后会在同一归档目录自动续传。",
    retryHint: "请查看执行结果并处理问题，再重试同一任务。", resuming: "恢复检查点", preflight: "预检",
    sourceVerify: "读取并校验源卡", checking: "核验续传检查点", copying: "复制中", verifying: "校验目标", sealing: "封存 MHL", complete: "已完成",
    files: "文件", bytes: "总复制量", fileBytes: "当前文件", rate: "复制速度", eta: "复制剩余时间",
    seconds: "秒", minutes: "分", hours: "时", progress: "转储进度",
    navigation: "工作区", tasks: "任务", volumes: "存储卷", presets: "工作流预设",
    newTask: "新建拷卡任务", close: "关闭", taskName: "任务名称", taskNameHint: "选填，默认使用源目录名",
    noPreset: "不使用预设", destination: "目标目录", verifyNote: "逐目标回读校验 · XXH64、SHA-256、ASC MHL",
    sourceRoot: "源卡挂载", destinationRoot: "归档挂载", capacity: "可用 / 总计", unavailable: "容量未知",
    browse: "浏览目录", up: "上一级", pickSource: "设为源", pickDestination: "添加目标",
    sourceDrop: "拖入或选择一个源目录", destinationDrop: "拖入或添加目标目录", loading: "正在加载目录…",
    emptyFolders: "没有子目录", noVolumes: "暂无可用挂载", remove: "移除",
    newPreset: "新建预设", editPreset: "编辑预设", presetName: "预设名称",
    savePreset: "保存预设", noPresets: "暂无预设。", usePreset: "用预设建任务",
    deletePreset: "删除预设", deleteConfirm: "删除这个预设？", edit: "编辑",
    targetResults: "目标与校验结果", pending: "待执行", copyTargets: "已完成目标", readonly: "只读来源", archiveRole: "归档目标",
    activeTarget: "当前目标", targetFiles: "文件份数", targetEta: "当前目标复制剩余",
    sameVolume: "两个或更多目标在同一存储卷上。这些副本无法应对整卷故障。",
    technicalDetails: "技术详情", verifiedFiles: "已校验文件",
  },
  en: {
    title: "Offload workspace", token: "Access token", connect: "Connect", source: "Source card directory", offload: "Start offload",
    hint: "Each offload gets a separate archive directory. The worker continues after you close this page.", history: "Job history",
    refresh: "Refresh", empty: "No offloads yet.", disconnect: "Disconnect", noCards: "No source card directories found",
    running: "Running", completed: "Completed", failed: "Failed", interrupted: "Interrupted", verify: "Verify MHL",
    offloadJob: "Offload", verifyJob: "Verify", details: "Worker result", accessError: "Invalid access token.",
    networkError: "Could not reach the console. Check the address and connection.",
    queued: "Queued", waiting_source: "Waiting for source", retry: "Retry job", waitHint: "Reconnect the original card to resume automatically into this archive.",
    retryHint: "Check the worker result, resolve the issue, then retry this job.", resuming: "Restoring checkpoint",
    preflight: "Preflight", checking: "Checking resume checkpoints", sourceVerify: "Verifying source", copying: "Copying", verifying: "Verifying destination",
    sealing: "Sealing MHL", complete: "Completed", files: "Files", bytes: "Total copied", fileBytes: "Current file",
    rate: "Copy speed", eta: "Copy time remaining", seconds: "s", minutes: "m", hours: "h", progress: "Offload progress",
    navigation: "Workspace", tasks: "Tasks", volumes: "Storage volumes", presets: "Workflow presets",
    newTask: "New offload", close: "Close", taskName: "Task name", taskNameHint: "Optional, defaults to the source folder name",
    noPreset: "No preset", destination: "Destination folders", verifyNote: "Read-back verification per destination · XXH64, SHA-256, ASC MHL",
    sourceRoot: "Source mount", destinationRoot: "Archive mount", capacity: "Free / total", unavailable: "Capacity unavailable",
    browse: "Browse folders", up: "Up one level", pickSource: "Set source", pickDestination: "Add destination",
    sourceDrop: "Drag or select a source folder", destinationDrop: "Drag or add destination folders", loading: "Loading folders…",
    emptyFolders: "No subfolders", noVolumes: "No accessible mounts", remove: "Remove",
    newPreset: "New preset", editPreset: "Edit preset", presetName: "Preset name",
    savePreset: "Save preset", noPresets: "No presets yet.", usePreset: "Create task with preset",
    deletePreset: "Delete preset", deleteConfirm: "Delete this preset?", edit: "Edit",
    targetResults: "Destinations and verification", pending: "Pending", copyTargets: "Destinations completed", readonly: "Read-only source", archiveRole: "Archive destination",
    activeTarget: "Current destination", targetFiles: "Files across targets", targetEta: "Time left on current copy",
    sameVolume: "Two or more destinations share a volume. These copies cannot protect against loss of that volume.",
    technicalDetails: "Technical details", verifiedFiles: "Files verified",
  },
};
const byId = (id) => document.getElementById(id);
let language = localStorage.getItem("dit-nas-language") || (navigator.language.startsWith("zh") ? "zh" : "en");
if (!Object.hasOwn(copy, language)) language = "en";
let token = "";
let snapshot = null;
let sending = false;
let requestNumber = 0;
let session = 0;
let page = "tasks";
let activePreset = null;
let errorMessage = "";
const unconfirmed = new Map();
const t = (key) => copy[language][key];
const message = (text) => { byId("message").textContent = text; };
function element(tag, text, className) {
  const node = document.createElement(tag);
  node.textContent = text;
  if (className) node.className = className;
  return node;
}
async function api(path, body) {
  const response = await fetch("/api/" + path, {
    method: body ? "POST" : "GET", headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
    body: body ? JSON.stringify(body) : undefined,
  });
  if (response.status === 401) throw new Error(t("accessError"));
  const data = await response.json();
  if (!response.ok) throw new Error(data.error || t("networkError"));
  return data;
}
function formatBytes(value) {
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  const index = value > 0 ? Math.min(units.length - 1, Math.floor(Math.log(value) / Math.log(1024))) : 0;
  const scale = Math.max(0, index);
  return new Intl.NumberFormat(language, { maximumFractionDigits: 1 }).format(value / 1024 ** scale) + " " + units[scale];
}
function formatEta(seconds) {
  const value = Math.ceil(seconds);
  const hours = Math.floor(value / 3600);
  const minutes = Math.floor((value % 3600) / 60);
  if (hours) return hours + t("hours") + " " + minutes + t("minutes");
  if (minutes) return minutes + t("minutes") + " " + (value % 60) + t("seconds");
  return value + t("seconds");
}

const folderDragType = "application/x-ditpro-nas-folder";
const maxDestinations = 8;

function action(label, handler, className) {
  const button = element("button", label, className);
  button.type = "button";
  button.onclick = handler;
  return button;
}

function folderLabel(role, path) {
  return path || t(role === "source" ? "sourceRoot" : "destinationRoot");
}

function capacityText(item) {
  return Number.isFinite(item.freeBytes) && Number.isFinite(item.totalBytes)
    ? formatBytes(item.freeBytes) + " / " + formatBytes(item.totalBytes)
    : t("unavailable");
}

function directoryPicker(id, role) {
  const root = byId(id);
  const heading = element("div", "", "picker-heading");
  const title = element("h3", "");
  const capacity = element("small", "");
  heading.append(title, capacity);
  const zone = element("div", "", "drop-zone");
  const toolbar = element("div", "", "directory-toolbar");
  const list = element("ul", "", "directory-list");
  root.append(heading, zone, toolbar, list);
  const isSource = role === "source";
  let selection = [];
  let listing = null;
  let error = "";
  let loading = false;
  let generation = 0;
  let pendingPath = "";
  const devices = new Map();
  const deviceRequests = new Set();

  function select(path) {
    if (isSource) selection = path ? [path] : [];
    else if (!selection.includes(path) && selection.length < maxDestinations) selection.push(path);
    renderSelection();
    renderListing();
    syncForms();
    if (!isSource && id === "destination-picker") void loadSelectedDevices();
  }

  async function loadSelectedDevices() {
    const activeSession = session;
    await Promise.all(selection.map(async (path) => {
      if (devices.has(path) || deviceRequests.has(path)) return;
      deviceRequests.add(path);
      try {
        const params = new URLSearchParams({ role, path });
        const data = await api("directories?" + params);
        if (activeSession === session && selection.includes(path)) devices.set(path, data.storageId || null);
      } catch { /* A missing mount will be rejected when the task is submitted. */ }
      finally {
        if (activeSession === session) deviceRequests.delete(path);
      }
    }));
    if (activeSession === session) syncForms();
  }

  function renderSelection() {
    const selected = element("ul", "", "selected-paths");
    for (const path of selection) {
      const item = element("li", "", "selected-path");
      const remove = action("×", () => {
        selection = selection.filter((value) => value !== path);
        renderSelection();
        renderListing();
        syncForms();
        zone.querySelector("button")?.focus();
      });
      remove.setAttribute("aria-label", t("remove") + " " + folderLabel(role, path));
      item.append(element("code", folderLabel(role, path)), remove);
      selected.append(item);
    }
    zone.replaceChildren(selection.length
      ? selected
      : element("span", t(isSource ? "sourceDrop" : "destinationDrop"), "drop-hint"));
  }

  function choose(path) {
    const parent = toolbar.querySelector(".directory-select");
    select(path);
    const next = [...list.querySelectorAll(".directory-select")].find((button) => !button.disabled);
    (next || zone.querySelector("button") || toolbar.querySelector("button") || parent)?.focus();
  }

  function choice(path) {
    const button = action(t(isSource ? "pickSource" : "pickDestination"), () => choose(path), "directory-select");
    button.disabled = (isSource && !path) || selection.includes(path) || (!isSource && selection.length >= maxDestinations);
    button.setAttribute("aria-label", button.textContent + " · " + folderLabel(role, path));
    return button;
  }

  function renderListing() {
    title.textContent = t(isSource ? "source" : "destination");
    capacity.textContent = listing ? capacityText(listing) : "";
    if (listing) capacity.title = t("capacity");
    root.setAttribute("aria-busy", String(loading));
    toolbar.replaceChildren();
    list.replaceChildren();
    if (loading || error) {
      toolbar.append(element("span", loading ? t("loading") : error, "directory-path"));
      if (error) toolbar.append(action(t("refresh"), () => load(pendingPath)));
      return;
    }
    if (!listing) return;
    const current = element("code", folderLabel(role, listing.path), "directory-path");
    current.tabIndex = -1;
    const up = action("↑", () => load(listing.parent, true));
    up.disabled = listing.parent == null;
    up.setAttribute("aria-label", t("up"));
    up.title = t("up");
    toolbar.append(up, current);
    if (!isSource || listing.path) toolbar.append(choice(listing.path));
    if (!listing.directories.length) list.append(element("li", t("emptyFolders"), "directory-empty"));
    for (const dir of listing.directories) {
      const row = element("li", "", "directory-row");
      row.draggable = true;
      row.ondragstart = (event) => {
        event.dataTransfer.setData(folderDragType, JSON.stringify({ role, path: dir.path }));
        event.dataTransfer.effectAllowed = "copy";
      };
      const open = action(dir.name, () => load(dir.path, true), "directory-open");
      open.title = dir.path;
      row.append(open, choice(dir.path));
      list.append(row);
    }
  }

  async function load(path = "", focus = false) {
    if (path == null) return;
    pendingPath = path;
    const request = ++generation;
    const activeSession = session;
    loading = true;
    error = "";
    renderListing();
    try {
      const params = new URLSearchParams({ role, path });
      const data = await api("directories?" + params);
      if (request !== generation || activeSession !== session) return;
      if (!Array.isArray(data.directories)) throw new Error(t("networkError"));
      listing = data;
      devices.set(data.path, data.storageId || null);
      for (const directory of data.directories) devices.set(directory.path, directory.storageId || null);
    } catch (err) {
      if (request !== generation || activeSession !== session) return;
      error = err.message || t("networkError");
      listing = null;
    }
    loading = false;
    renderListing();
    syncForms();
    if (focus) (toolbar.querySelector("code") || toolbar.querySelector("button"))?.focus();
  }

  zone.ondragover = (event) => {
    if (!event.dataTransfer.types.includes(folderDragType)) return;
    event.preventDefault();
    zone.classList.add("drag-over");
  };
  zone.ondragleave = (event) => {
    if (!(event.relatedTarget instanceof Node) || !zone.contains(event.relatedTarget)) zone.classList.remove("drag-over");
  };
  zone.ondrop = (event) => {
    event.preventDefault();
    zone.classList.remove("drag-over");
    try {
      const payload = JSON.parse(event.dataTransfer.getData(folderDragType));
      if (payload.role === role && listing?.directories.some((item) => item.path === payload.path)) select(payload.path);
    } catch { /* Ignore external files and other drag data. */ }
  };

  return {
    load,
    values: () => selection.slice(),
    sameDevice() {
      const ids = selection.map((path) => devices.get(path)).filter(Boolean);
      return new Set(ids).size !== ids.length;
    },
    set(paths) {
      selection = [...new Set(paths)].slice(0, isSource ? 1 : maxDestinations);
      renderSelection();
      renderListing();
      if (!isSource && id === "destination-picker") void loadSelectedDevices();
    },
    render() {
      renderSelection();
      renderListing();
    },
    reset() {
      generation++;
      listing = null;
      loading = false;
      error = "";
      pendingPath = "";
      devices.clear();
      deviceRequests.clear();
      this.set([]);
    },
  };
}

const sourcePicker = directoryPicker("source-picker", "source");
const destinationPicker = directoryPicker("destination-picker", "destination");
const presetPicker = directoryPicker("preset-picker", "destination");

const busy = () => sending || (snapshot?.jobs || []).some((job) => ["queued", "running"].includes(job.state));
function syncForms() {
  byId("start").disabled = busy() || !sourcePicker.values().length || !destinationPicker.values().length;
  byId("save-preset").disabled = sending || !presetPicker.values().length || !byId("preset-name").value.trim();
  byId("destination-warning").hidden = !destinationPicker.sameDevice();
}

function setPage(next) {
  page = next;
  for (const section of document.querySelectorAll("[data-view]")) section.hidden = section.dataset.view !== page;
  for (const button of document.querySelectorAll("[data-page]")) {
    if (button.dataset.page === page) button.setAttribute("aria-current", "page");
    else button.removeAttribute("aria-current");
  }
  byId(page + "-heading").focus({ preventScroll: true });
}

function openTask(preset = null, mountedFolder = null) {
  setPage("tasks");
  sourcePicker.reset();
  destinationPicker.reset();
  destinationPicker.set(preset?.destinations || []);
  byId("task-name").value = "";
  syncPresetOptions(preset?.id || "");
  byId("offload").hidden = false;
  byId("new-task").hidden = true;
  void sourcePicker.load(mountedFolder?.role === "source" ? mountedFolder.path : "");
  void destinationPicker.load(mountedFolder?.role === "destination" ? mountedFolder.path : "");
  syncForms();
  byId("offload-heading").focus();
}

function closeTask() {
  byId("offload").hidden = true;
  byId("new-task").hidden = false;
  byId("new-task").focus();
}

function openPreset(preset = null) {
  activePreset = preset;
  presetPicker.reset();
  presetPicker.set(preset?.destinations || []);
  byId("preset-name").value = preset?.name || "";
  byId("preset-editor").hidden = false;
  byId("new-preset").hidden = true;
  byId("preset-heading").textContent = t(preset ? "editPreset" : "newPreset");
  void presetPicker.load();
  syncForms();
  byId("preset-name").focus();
}

function closePreset() {
  byId("preset-editor").hidden = true;
  byId("new-preset").hidden = false;
  byId("new-preset").focus();
}

function syncPresetOptions(selected = byId("task-preset").value) {
  const field = byId("task-preset");
  const presets = snapshot?.presets || [];
  const key = JSON.stringify([language, presets]);
  if (field.renderSignature !== key) {
    field.renderSignature = key;
    field.replaceChildren(new Option(t("noPreset"), ""), ...presets.map((preset) => new Option(preset.name, preset.id)));
  }
  field.value = presets.some((preset) => preset.id === selected) ? selected : "";
}

function renderLists() {
  const volumes = snapshot.volumes || [];
  const presets = snapshot.presets || [];
  const volumeList = byId("volumes");
  const volumeKey = JSON.stringify([language, volumes]);
  if (volumeList.renderSignature !== volumeKey) {
    volumeList.renderSignature = volumeKey;
    volumeList.replaceChildren(...volumes.map((volume) => {
      const row = element("li", "", "volume-row");
      const metadata = element("div", "", "row-meta");
      const path = volume.path || "";
      metadata.append(element("strong", volume.name || folderLabel(volume.role, path)),
        element("span", t(volume.role === "source" ? "readonly" : "archiveRole")));
      if (path) metadata.append(element("code", path));
      metadata.append(element("span", t("capacity") + " · " + capacityText(volume)));
      const browse = action(t("browse"), () => openTask(null, { role: volume.role, path }));
      row.append(metadata, browse);
      return row;
    }));
    if (!volumes.length) volumeList.append(element("li", t("noVolumes"), "directory-empty"));
  }
  const presetList = byId("preset-list");
  const presetKey = JSON.stringify([language, presets, sending]);
  byId("no-presets").hidden = presets.length > 0;
  if (presetList.renderSignature !== presetKey) {
    presetList.renderSignature = presetKey;
    presetList.replaceChildren(...presets.map((preset) => {
      const row = element("li", "", "preset-row");
      const metadata = element("div", "", "row-meta");
      metadata.append(element("strong", preset.name),
        element("span", preset.destinations.map((path) => folderLabel("destination", path)).join(" · ")));
      const actions = element("div", "", "row-actions");
      const remove = action(t("deletePreset"), async () => {
        if (window.confirm(t("deleteConfirm"))) {
          const deleted = await submit("presets/delete", { id: preset.id });
          if (deleted && activePreset?.id === preset.id) closePreset();
        }
      });
      remove.disabled = sending;
      actions.append(action(t("edit"), () => openPreset(preset)), action(t("usePreset"), () => openTask(preset)), remove);
      row.append(metadata, actions);
      return row;
    }));
  }
}

function progressPanel(job) {
  const value = job.progress;
  const panel = element("section", "", "job-progress");
  panel.setAttribute("aria-label", t("progress"));
  const progressLine = element("div", "", "progress-line");
  const bar = document.createElement("progress");
  bar.setAttribute("aria-label", t("bytes"));
  progressLine.append(bar);
  if (value.totalBytes > 0) {
    bar.max = value.totalBytes;
    bar.value = Math.min(value.copiedBytes, value.totalBytes);
    const percent = Math.floor(100 * bar.value / bar.max);
    const readout = element("span", percent + "%", "progress-percent");
    readout.setAttribute("aria-hidden", "true");
    progressLine.append(readout);
  }
  panel.append(progressLine);
  const metrics = element("dl", "", "metrics");
  function metric(label, text) {
    const group = document.createElement("div");
    group.append(element("dt", label), element("dd", text));
    metrics.append(group);
  }
  metric(t("bytes"), formatBytes(value.copiedBytes) + " / " + formatBytes(value.totalBytes));
  metric(t(job.destinations?.length > 1 ? "targetFiles" : "files"), value.completedFiles + " / " + value.totalFiles);
  if (job.state === "running" && value.phase === "copying") {
    if (value.activeDestination != null && job.destinations?.length > 1) {
      metric(t("activeTarget"), folderLabel("destination", value.activeDestination));
    }
    metric(t("rate"), value.bytesPerSecond != null ? formatBytes(value.bytesPerSecond) + "/s" : "—");
    metric(t(job.destinations?.length > 1 ? "targetEta" : "eta"), value.etaSeconds != null ? formatEta(value.etaSeconds) : "—");
  }
  panel.append(metrics);
  if (value.file && job.state !== "completed") {
    const current = element("div", "", "current-file");
    current.append(element("span", t("fileBytes")), element("code", value.file));
    if (job.state === "running" && value.phase === "copying" && value.fileTotal > 0) {
      const percent = Math.min(100, Math.floor(100 * value.fileBytes / value.fileTotal));
      current.append(element("span", percent + "% · " + formatBytes(value.fileBytes) + " / " + formatBytes(value.fileTotal)));
      const fileBar = document.createElement("progress");
      fileBar.setAttribute("aria-label", t("fileBytes"));
      fileBar.max = value.fileTotal;
      fileBar.value = Math.min(value.fileBytes, value.fileTotal);
      current.append(fileBar);
    }
    panel.append(current);
  }
  return panel;
}

function resultPanel(job, previous, disabled) {
  const targets = job.destinations || [];
  if (!targets.length && !job.detail) return null;
  const details = element("details", "", "job-details");
  details.open = Boolean(previous?.querySelector(".job-details[open]"));
  details.append(element("summary", t(targets.length ? "targetResults" : "details")));
  const technical = [];
  if (targets.length) {
    const list = element("ul", "", "target-results");
    for (const destination of targets) {
      const item = element("li", "", "target-row");
      const info = element("div", "", "row-meta");
      const path = destination.path || "";
      const progress = destination.progress;
      info.append(element("strong", folderLabel("destination", path)),
        element("code", destination.archive || folderLabel("destination", path)),
        element("span", t(destination.state) || destination.state, "badge " + destination.state));
      if (progress?.totalBytes > 0) {
        info.append(element("span", formatBytes(progress.copiedBytes) + " / " + formatBytes(progress.totalBytes)));
      }
      item.append(info);
      if (destination.detail) {
        let result = destination.detail;
        if (typeof result === "string") {
          try { result = JSON.parse(result); } catch { /* Plain worker errors remain text. */ }
        }
        const count = result?.passed ?? result?.totalFiles;
        if (destination.state === "completed" && Number.isInteger(count)) {
          info.append(element("span", t("verifiedFiles") + " " + count));
        }
        if (destination.state === "failed") {
          const error = typeof result === "string" ? result : result?.error;
          if (typeof error === "string") info.append(element("span", error, "target-error"));
        }
        technical.push({ path: destination.archive, result });
      }
      if (job.kind === "offload" && job.state === "completed" && destination.state === "completed" && targets.length > 1) {
        const verify = action(t("verify"), () => submit("verify", { job: job.id, target: path }));
        verify.disabled = disabled;
        verify.setAttribute("aria-label", t("verify") + " · " + folderLabel("destination", path));
        item.append(verify);
      }
      list.append(item);
    }
    details.append(list);
  }
  if (job.detail && !targets.some((target) => target.detail === job.detail)) {
    if (!targets.length) {
      details.append(element("pre", typeof job.detail === "string" ? job.detail : JSON.stringify(job.detail, null, 2)));
    } else if (job.state === "failed") {
      technical.push({ result: job.detail });
    }
  }
  if (technical.length) {
    const raw = element("details", "", "technical-result");
    raw.open = Boolean(previous?.querySelector(".technical-result[open]"));
    raw.append(element("summary", t("technicalDetails")), element("pre", JSON.stringify(technical, null, 2)));
    details.append(raw);
  }
  return details;
}

function render() {
  document.documentElement.lang = language === "zh" ? "zh-CN" : "en";
  byId("language").textContent = language === "en" ? "中文" : "English";
  document.querySelectorAll("[data-i18n]").forEach((node) => { node.textContent = t(node.dataset.i18n); });
  document.querySelectorAll("[data-i18n-label]").forEach((node) => node.setAttribute("aria-label", t(node.dataset.i18nLabel)));
  document.querySelectorAll("[data-i18n-placeholder]").forEach((node) => { node.placeholder = t(node.dataset.i18nPlaceholder); });
  byId("login").hidden = Boolean(snapshot);
  byId("workspace").hidden = !snapshot;
  if (!snapshot) return;
  syncPresetOptions();
  syncForms();
  renderLists();
  const disabled = busy();
  byId("empty").hidden = snapshot.jobs.length > 0;
  const list = byId("jobs");
  const existing = new Map([...list.children].map((row) => [row.dataset.job, row]));
  const focused = document.activeElement;
  const focusedJob = focused?.closest("#jobs li")?.dataset.job;
  const items = snapshot.jobs.map((job) => {
    const previous = existing.get(job.id);
    const sourcePresent = job.sourceAvailable ??
      (snapshot.sources || []).some((path) => job.source === path || job.source.startsWith(path + "/"));
    const signature = JSON.stringify([language, disabled, sourcePresent, job]);
    if (previous?.renderSignature === signature) return previous;
    const row = document.createElement("li");
    row.dataset.job = job.id;
    row.renderSignature = signature;
    row.classList.toggle("is-active", job.state === "running");
    const title = element("div", "", "job-title");
    const targets = (job.destinations || []).map((target) => folderLabel("destination", target.path));
    const route = targets.length ? job.source + " → " + targets.join(" + ") : job.source;
    const name = job.name || t(job.kind === "offload" ? "offloadJob" : "verifyJob") + " · " + route;
    const runningPhase = job.state === "running" && job.progress?.phase !== "complete"
      ? t(job.progress?.phase) : undefined;
    title.append(element("strong", name),
      element("span", runningPhase || t(job.state) || job.state, "badge " + job.state));
    const time = element("time", new Date(job.created).toLocaleString(language));
    time.dateTime = job.created;
    const meta = element("div", "", "task-meta");
    if (job.name) meta.append(element("span", route, "task-route"));
    if (job.archive && !targets.length) meta.append(element("code", job.archive, "archive"));
    meta.append(time);
    if (job.destinations?.length > 1) {
      const count = job.destinations.filter((target) => target.state === "completed").length;
      meta.append(element("span", t("copyTargets") + " " + count + " / " + job.destinations.length));
    }
    row.append(title, meta);
    if (job.progress) row.append(progressPanel(job));
    if (job.state === "waiting_source" || job.state === "failed") {
      row.append(element("p", t(job.state === "waiting_source" ? "waitHint" : "retryHint"), "hint"));
      const retry = action(t("retry"), () => submit("retry", { job: job.id, attempt: job.attempt }));
      retry.disabled = disabled || (job.kind === "offload" && job.state === "waiting_source" && !sourcePresent);
      row.append(retry);
    }
    const details = resultPanel(job, previous, disabled);
    if (details) row.append(details);
    if (job.kind === "offload" && job.state === "completed") {
      const button = action(t("verify"), () => submit("verify", { job: job.id }));
      button.disabled = disabled;
      const actions = element("div", "", "row-actions");
      actions.append(button);
      row.append(actions);
    }
    return row;
  });
  items.forEach((row, index) => {
    const current = list.children[index];
    if (current === row) return;
    if (current?.dataset.job === row.dataset.job) current.replaceWith(row);
    else list.insertBefore(row, current || null);
  });
  while (list.children.length > items.length) list.lastElementChild.remove();
  if (focusedJob && !focused.isConnected && ["SUMMARY", "BUTTON"].includes(focused.tagName)) {
    const replacement = items.find((row) => row.dataset.job === focusedJob);
    const actions = replacement?.querySelectorAll(focused.tagName.toLowerCase()) || [];
    [...actions].find((node) => node.textContent === focused.textContent &&
      node.getAttribute("aria-label") === focused.getAttribute("aria-label"))?.focus({ preventScroll: true });
  }
}
async function refresh() {
  const number = ++requestNumber;
  try {
    const data = await api("console");
    if (number !== requestNumber) return;
    const changed = JSON.stringify(snapshot) !== JSON.stringify(data);
    snapshot = data;
    if (changed) render();
    message(errorMessage);
    return true;
  } catch (error) {
    if (number === requestNumber) message(error.message || t("networkError"));
    return false;
  }
}
async function submit(path, payload) {
  if (sending) return false;
  const currentSession = session;
  const key = JSON.stringify([path, payload]);
  if (!unconfirmed.has(key)) {
    const bytes = crypto.getRandomValues(new Uint8Array(16));
    unconfirmed.set(key, Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join(""));
  }
  sending = true;
  errorMessage = "";
  message("");
  render();
  try {
    await api(path, { ...payload, requestId: unconfirmed.get(key) });
    if (session !== currentSession) return false;
    unconfirmed.delete(key);
    await refresh();
    return session === currentSession;
  } catch (error) {
    if (session === currentSession) {
      errorMessage = error.message || t("networkError");
      message(errorMessage);
    }
    return false;
  } finally {
    if (session === currentSession) { sending = false; render(); }
  }
}
byId("login").onsubmit = async (event) => {
  event.preventDefault();
  token = byId("token").value.trim();
  await refresh();
  if (snapshot) {
    byId("token").value = "";
    byId("tasks-heading").focus();
  }
};
byId("offload").onsubmit = async (event) => {
  event.preventDefault();
  if (byId("start").disabled) return;
  const result = await submit("offload", {
    source: sourcePicker.values()[0],
    destinations: destinationPicker.values(),
    name: byId("task-name").value.trim(),
  });
  if (result) {
    closeTask();
  }
};
byId("preset-editor").onsubmit = async (event) => {
  event.preventDefault();
  const name = byId("preset-name").value.trim();
  if (byId("save-preset").disabled || !name) return;
  const payload = { name, destinations: presetPicker.values() };
  if (activePreset) payload.id = activePreset.id;
  if (await submit("presets", payload)) closePreset();
};
for (const button of document.querySelectorAll("[data-page]")) button.onclick = () => setPage(button.dataset.page);
byId("task-preset").onchange = () => {
  const preset = (snapshot?.presets || []).find((item) => item.id === byId("task-preset").value);
  destinationPicker.set(preset?.destinations || []);
  syncForms();
};
byId("preset-name").oninput = syncForms;
byId("new-task").onclick = () => openTask();
byId("new-preset").onclick = () => openPreset();
byId("close-task").onclick = closeTask;
byId("close-preset").onclick = closePreset;
for (const id of ["refresh", "refresh-volumes"]) byId(id).onclick = () => {
  errorMessage = "";
  void refresh();
};
byId("disconnect").onclick = () => {
  ++requestNumber;
  ++session;
  sending = false;
  unconfirmed.clear();
  token = "";
  snapshot = null;
  errorMessage = "";
  message("");
  sourcePicker.reset();
  destinationPicker.reset();
  presetPicker.reset();
  byId("offload").hidden = true;
  byId("new-task").hidden = false;
  byId("preset-editor").hidden = true;
  byId("new-preset").hidden = false;
  setPage("tasks");
  render();
  byId("token").focus();
};
byId("language").onclick = () => {
  language = language === "zh" ? "en" : "zh";
  localStorage.setItem("dit-nas-language", language);
  render();
  sourcePicker.render();
  destinationPicker.render();
  presetPicker.render();
  byId("preset-heading").textContent = t(activePreset ? "editPreset" : "newPreset");
};
setInterval(() => { if (snapshot && !sending && !document.hidden) refresh(); }, 1000);
render();
