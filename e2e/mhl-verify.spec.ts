import { test, expect } from "./fixtures/app.fixture";
import { navItem, navItemActive } from "./helpers/selectors";

test.describe("MHL Verify View", () => {
  test("can run a demo MHL verification", async ({ appPage: page }) => {
    await page.locator(navItem("MHL Verify")).click();
    await expect(page.locator(navItemActive("MHL Verify"))).toBeVisible();
    await expect(page.getByRole("heading", { name: "MHL Verify" })).toBeVisible();

    await page.getByRole("button", { name: "Select Folder" }).click();
    await expect(page.getByPlaceholder(/Select a folder/)).toHaveValue(/RAID_SHUTTLE_01/);

    await page.getByRole("button", { name: "Verify", exact: true }).click();
    await expect(page.getByText("PASS").first()).toBeVisible();
    await expect(page.getByText("No issues detected")).toBeVisible();
    await page.locator(navItem("Reports")).click();
    await page.locator(navItem("MHL Verify")).click();
    await expect(page.getByRole("status").filter({ hasText: "PASS" })).toBeVisible();

    await page.getByRole("button", { name: "Select MHL" }).click();
    await expect(page.getByText("PASS", { exact: true })).toHaveCount(0);
    await expect(page.getByRole("checkbox", { name: /Chain only/ })).toBeDisabled();
    await page.getByRole("button", { name: "Verify", exact: true }).click();
    await expect(page.locator(".mhl-result-card").filter({ hasText: "Chain" })).toContainText("Not checked");
    await expect(page.locator(".mhl-result-card").filter({ hasText: "Files" })).toContainText("42/42");
  });

  test("validates generation numbers and identifies chain-only results", async ({ appPage: page }) => {
    await page.locator(navItem("MHL Verify")).click();
    await page.getByRole("button", { name: "Select Folder" }).click();
    const generation = page.getByRole("spinbutton", { name: "Generation" });
    const verify = page.getByRole("button", { name: "Verify", exact: true });
    await generation.fill("0");
    await expect(verify).toBeDisabled();
    await generation.fill("1.5");
    await expect(verify).toBeDisabled();
    await generation.fill("2");
    await verify.click();
    await expect(page.getByRole("alert")).toContainText("generation 1 only");

    await page.getByRole("checkbox", { name: /Chain only/ }).check();
    await expect(generation).toBeDisabled();
    await verify.click();
    await expect(page.locator(".mhl-result-card").filter({ hasText: "Files" })).toContainText("Not checked");
    await expect(page.locator(".mhl-result-card").filter({ hasText: "Chain" })).toContainText("1/1");
  });
});
