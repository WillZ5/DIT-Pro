import { test, expect } from "@playwright/test";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";

const assets = [
  ["/nas-console-test", "nas/web/index.html", "text/html"],
  ["/console.js", "nas/web/console.js", "text/javascript"],
  ["/console.css", "nas/web/console.css", "text/css"],
  ["/design.css", "src/index.css", "text/css"],
  ["/dit-pro.svg", "website/dit-pro-negative.svg", "image/svg+xml"],
] as const;

for (const [url, asset, type] of assets) {
  const body = await readFile(resolve(asset));
  test.beforeEach(async ({ page }) => {
    await page.route("**" + url, (route) => route.fulfill({ body, contentType: type }));
  });
}

test("NAS progress, reconnect and retry follow the job returned by the service", async ({ page }) => {
  const job = {
    id: "console-job", kind: "offload", state: "running", source: "CAM_A", archive: "original-archive",
    created: "2026-05-01T01:00:00Z", attempt: 1, detail: "",
    progress: {
      phase: "copying", file: "A/clip.bin", fileBytes: 512 * 1024, fileTotal: 1024 * 1024,
      completedFiles: 1, totalFiles: 3, copiedBytes: 1024 * 1024, totalBytes: 4 * 1024 * 1024,
      bytesPerSecond: 1024 * 1024 as number | null, etaSeconds: 3 as number | null,
    },
  };
  let sources = ["CAM_A"];
  let retryPayload: Record<string, unknown> | null = null;
  await page.route("**/api/console", (route) => route.fulfill({ json: { jobs: [job], sources } }));
  await page.route("**/api/retry", (route) => {
    retryPayload = route.request().postDataJSON();
    job.attempt++;
    job.state = "running";
    job.progress.phase = "copying";
    job.progress.bytesPerSecond = job.progress.etaSeconds = null;
    return route.fulfill({ status: 202, json: { id: job.id } });
  });
  await page.addInitScript(() => localStorage.setItem("dit-nas-language", "zh"));
  await page.setViewportSize({ width: 360, height: 720 });
  await page.goto("/nas-console-test");
  await page.getByLabel("访问令牌").fill("test-token");
  await page.getByRole("button", { name: "连接工作台" }).click();
  await expect(page.getByText("1 MiB/s", { exact: true })).toBeVisible();
  await expect(page.getByText("3秒", { exact: true })).toBeVisible();
  await expect(page.getByText("1 MiB / 4 MiB", { exact: true })).toBeVisible();
  await expect(page.getByText("1 / 3", { exact: true })).toBeVisible();
  await expect(page.getByText("A/clip.bin", { exact: true })).toBeVisible();
  await expect(page.getByText("50% · 512 KiB / 1 MiB")).toBeVisible();
  await expect(page.getByRole("progressbar", { name: "当前文件" })).toHaveAttribute("value", String(512 * 1024));
  await page.getByRole("button", { name: "Language / 语言" }).click();
  await expect(page.getByText("Copy time remaining")).toBeVisible();

  sources = [];
  job.state = "waiting_source";
  await page.getByRole("button", { name: "Refresh" }).click();
  await expect(page.getByText("Waiting for source", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Retry job" })).toBeDisabled();
  await expect(page.getByText("Copy time remaining")).toHaveCount(0);
  sources = ["CAM_A"];
  job.attempt++;
  job.state = "running";
  job.progress.phase = "checking";
  await page.getByRole("button", { name: "Refresh" }).click();
  await expect(page.getByText("Checking resume checkpoints")).toBeVisible();
  await expect(page.getByRole("progressbar", { name: "Current file" })).toHaveCount(0);

  job.state = "failed";
  job.detail = "Source changed.";
  await page.getByRole("button", { name: "Refresh" }).click();
  await page.getByRole("button", { name: "Retry job" }).click();
  await expect(page.getByText("Copy speed")).toBeVisible();
  expect(retryPayload).toMatchObject({ job: "console-job", attempt: 2 });
  expect(retryPayload?.["requestId"]).toMatch(/^[a-f0-9]{32}$/);
  await expect(page.locator(".metrics dd", { hasText: /^—$/ })).toHaveCount(2);

  job.state = "completed";
  job.progress.phase = "complete";
  await page.getByRole("button", { name: "Refresh" }).click();
  await expect(page.getByRole("button", { name: "Verify MHL" })).toBeVisible();
  await expect(page.getByText("Copy speed")).toHaveCount(0);
  await expect(page.getByText("Copy time remaining")).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
});

test("choose nested source with drag and save a reusable two-destination workflow", async ({ page }) => {
  const presets: { id: string; name: string; destinations: string[] }[] = [];
  const volumes = [
    { role: "source", name: "Reader", path: "", totalBytes: 100, freeBytes: 50 },
    { role: "destination", name: "Archive", path: "", totalBytes: 1000, freeBytes: 750 },
  ];
  let submitted: Record<string, unknown> | null = null;
  await page.addInitScript(() => localStorage.setItem("dit-nas-language", "en"));
  await page.route("**/api/console", (route) => route.fulfill({
    json: { jobs: [], sources: ["CAM A"], presets, volumes },
  }));
  await page.route("**/api/directories?*", (route) => {
    const { searchParams } = new URL(route.request().url());
    const role = searchParams.get("role"), path = searchParams.get("path") || "";
    const paths = role === "source" ? (path ? ["CAM A/Day 01"] : ["CAM A"]) : ["Backup 1", "Backup 2"];
    return route.fulfill({ json: {
      path, parent: path ? "" : null, totalBytes: 1000, freeBytes: 750, storageId: "main",
      directories: paths.map((path) => ({ path, name: path.split("/").at(-1), storageId: "main" })),
    } });
  });
  await page.route("**/api/presets", (route) => {
    const preset = { ...route.request().postDataJSON(), id: "two-targets" };
    presets.push(preset);
    return route.fulfill({ json: preset });
  });
  await page.route("**/api/offload", (route) => {
    submitted = route.request().postDataJSON();
    return route.fulfill({ status: 202, json: { id: "new-job" } });
  });

  await page.goto("/nas-console-test");
  await page.getByLabel("Access token").fill("test-token");
  await page.getByRole("button", { name: "Connect", exact: true }).click();
  await page.getByRole("button", { name: "Storage volumes", exact: true }).click();
  await expect(page.locator("#volumes strong", { hasText: "Reader" })).toBeVisible();

  await page.getByRole("button", { name: "Workflow presets", exact: true }).click();
  await page.getByRole("button", { name: "New preset", exact: true }).click();
  await page.getByLabel("Preset name").fill("Two backups");
  const presetPicker = page.locator("#preset-picker");
  await presetPicker.locator(".directory-row", { hasText: "Backup 1" }).locator(".directory-select").click();
  await presetPicker.locator(".directory-row", { hasText: "Backup 2" }).locator(".directory-select").click();
  await page.getByRole("button", { name: "Save preset", exact: true }).click();
  await page.getByRole("button", { name: "Create task with preset", exact: true }).click();
  const columns = page.locator(".transfer-columns");
  await expect(columns).toHaveCSS("border-top-width", "0px");
  await expect(columns).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");

  const source = page.locator("#source-picker");
  await source.getByRole("button", { name: "CAM A", exact: true }).click();
  await source.locator(".directory-row", { hasText: "Day 01" }).dragTo(source.locator(".drop-zone"));
  await page.getByLabel("Task name").fill("Day 01");
  await page.getByRole("button", { name: "Start offload", exact: true }).click();
  await expect.poll(() => submitted).toMatchObject({
    name: "Day 01", source: "CAM A/Day 01", destinations: ["Backup 1", "Backup 2"],
  });
});
