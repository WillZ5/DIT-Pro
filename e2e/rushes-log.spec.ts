import { test, expect } from "./fixtures/app.fixture";

test("clearing the rushes date hides the prior report and disables generation", async ({ appPage: page }) => {
  await page.getByRole("button", { name: "Rushes Log", exact: true }).click();
  await expect(page.locator(".rushes-log-table")).toBeVisible();
  await page.getByLabel("Select a date").fill("");
  await expect(page.locator(".rushes-log-table")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Generate Log" })).toBeDisabled();
  await expect(page.getByRole("button", { name: "Export CSV" })).toHaveCount(0);
});
