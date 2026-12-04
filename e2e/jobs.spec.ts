import { test, expect } from "./fixtures/app.fixture";
import { MOCK_JOBS, MOCK_SETTINGS } from "../src/utils/mockData";

test("filters scope selection and bulk actions to the visible jobs", async ({ appPage: page }) => {
  const completed = MOCK_JOBS.filter((job) => job.status === "completed");
  await page.getByRole("button", { name: /^Completed \d+$/ }).click();
  await expect(page.locator(".job-card")).toHaveCount(completed.length);
  await page.getByLabel("Select All", { exact: true }).check();
  await expect(page.getByRole("button", { name: `Delete Selected (${completed.length})` })).toBeVisible();
  await expect(page.getByRole("button", { name: /Terminate Selected/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: /Pause Selected/ })).toHaveCount(0);

  await page.getByRole("button", { name: /^Needs attention \d+$/ }).click();
  await expect(page.getByLabel("Select All", { exact: true })).not.toBeChecked();
  await expect(page.getByRole("button", { name: /Delete Selected/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Recover", exact: true }).first()).toBeVisible();
  await page.getByRole("button", { name: /^Running 0$/ }).click();
  await expect(page.getByRole("heading", { name: "No jobs in this view" })).toBeVisible();
  await page.getByRole("button", { name: "All jobs", exact: true }).click();
  await expect(page.locator(".job-card")).toHaveCount(MOCK_JOBS.length);
});

for (const lowSpace of [false, true]) {
  test(`a failed conflict check blocks the offload ${lowSpace ? "after a space warning" : "with sufficient space"}`, async ({ appPage: page }) => {
    await page.getByRole("button", { name: /New Offload/ }).click();
    const dialog = page.getByRole("dialog", { name: "New Offload" });
    await dialog.getByRole("button", { name: "Browse" }).click();
    await dialog.getByRole("button", { name: /Add Destination/ }).click();

    // Feed native command responses at the IPC boundary after picking demo paths.
    const calls: string[] = [];
    await page.exposeFunction("testJobInvoke", (command: string) => {
      calls.push(command);
      switch (command) {
        case "scan_source_size": return { success: true, data: { totalFiles: 1, totalBytes: 100 } };
        case "preflight_check": return { success: true, data: lowSpace
          ? [{ path: "/test", availableBytes: 90, requiredBytes: 100, deficitBytes: 10 }] : [] };
        case "detect_conflicts": return { success: false, error: "Destination unavailable" };
        case "list_jobs": return { success: true, data: MOCK_JOBS };
        default: throw new Error(`Unexpected IPC command ${command}`);
      }
    });
    await page.evaluate(() => {
      Object.defineProperty(window, "__TAURI_INTERNALS__", { value: { invoke: Reflect.get(window, "testJobInvoke") } });
    });
    await dialog.getByRole("button", { name: "Start Offload" }).click();
    if (lowSpace) await page.getByRole("button", { name: "Proceed Anyway" }).click();
    await expect(page.getByRole("alert")).toContainText("Destination unavailable");
    expect(calls).toContain("detect_conflicts");
    expect(calls).not.toContain("start_offload");
  });
}

test("removing a destination during a speed check keeps it out of the offload", async ({ appPage: page }) => {
  await page.getByRole("button", { name: /New Offload/ }).click();
  const dialog = page.getByRole("dialog", { name: "New Offload" });
  await dialog.getByRole("button", { name: "Browse" }).click();
  await dialog.getByRole("button", { name: /Add Destination/ }).click();
  await dialog.getByRole("button", { name: /Add Destination/ }).click();
  await dialog.getByLabel("Cascade Copy", { exact: true }).check();

  let finishMeasure: () => void = () => {};
  let measuring = false;
  let started: string[] = [];
  await page.exposeFunction("testBenchmarkInvoke", async (cmd: string, args: { path?: string; request?: { destPaths: string[] } }) => {
    switch (cmd) {
      case "benchmark_dest_speed":
        if (args.path?.endsWith("01")) {
          measuring = true;
          await new Promise<void>((resolve) => { finishMeasure = resolve; });
        }
        return { success: true, data: args.path?.endsWith("01") ? 10 : 20 };
      case "scan_source_size": return { success: true, data: { totalFiles: 1, totalBytes: 100 } };
      case "preflight_check":
      case "detect_conflicts": return { success: true, data: [] };
      case "start_offload":
        started = args.request?.destPaths || [];
        return { success: true, data: "benchmark-test" };
      case "list_jobs": return { success: true, data: MOCK_JOBS };
      default: throw new Error(`Unexpected IPC command ${cmd}`);
    }
  });
  await page.evaluate(() => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: { invoke: Reflect.get(window, "testBenchmarkInvoke") } });
  });
  await dialog.getByLabel("Cascade Speed Priority").check();
  await expect.poll(() => measuring).toBe(true);
  await dialog.locator(".dest-item").last().getByTitle("Delete").click();
  finishMeasure();
  await dialog.getByRole("button", { name: "Start Offload" }).click();
  await expect.poll(() => started).toEqual(["/Volumes/RAID_SHUTTLE_01"]);
});

for (const response of ["saved", "missing", "rejected"] as const) {
  test(`offload setup handles a delayed ${response} settings response`, async ({ appPage: page }) => {
    let releaseSettings!: () => void;
    const gate = new Promise<void>((resolve) => { releaseSettings = resolve; });
    await page.exposeFunction("setupInvoke", async (cmd: string, args: { options?: { title: string } }) => {
      switch (cmd) {
        case "get_settings":
          await gate;
          if (response === "rejected") throw new Error("Test settings read failure");
          return { success: true, data: response === "missing" ? null : {
            ...MOCK_SETTINGS, offload: { ...MOCK_SETTINGS.offload, sourceVerify: false, cascade: false },
          } };
        case "list_presets": return { success: true, data: [] };
        case "list_jobs": return { success: true, data: MOCK_JOBS };
        case "plugin:dialog|open": return args.options?.title === "Destinations" ? "/archive" : "/card";
        default: throw new Error(`Unexpected IPC command ${cmd}`);
      }
    });
    await page.evaluate(() => {
      Object.defineProperty(window, "__TAURI_INTERNALS__", { value: { invoke: Reflect.get(window, "setupInvoke") } });
    });
    await page.getByRole("button", { name: /New Offload/ }).click();
    const dialog = page.getByRole("dialog", { name: "New Offload" });
    await dialog.getByRole("button", { name: "Browse" }).click();
    await dialog.getByRole("button", { name: /Add Destination/ }).click();
    const cascade = dialog.getByRole("checkbox", { name: "Cascade Copy", exact: true });
    try {
      await expect(cascade).toBeDisabled();
      await expect(dialog.getByLabel("Workflow Preset")).toBeDisabled();
      await expect(dialog.getByRole("button", { name: /Loading/ })).toBeDisabled();
    } finally {
      releaseSettings();
    }
    await expect(dialog.getByRole("button", { name: "Start Offload" })).toBeEnabled();
    if (response === "saved") {
      await expect(dialog.getByRole("checkbox", { name: "Source Verify", exact: true })).not.toBeChecked();
    } else {
      await expect(dialog.getByRole("status")).toContainText("Could not load saved defaults");
      await expect(dialog.getByRole("checkbox", { name: "Source Verify", exact: true })).toBeChecked();
    }
    await cascade.check();
    await expect(dialog.getByLabel("Cascade Speed Priority")).toBeEnabled();
  });
}
