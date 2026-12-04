import { test, expect } from "./fixtures/app.fixture";

test("switches the application and document language and persists the choice", async ({ appPage: page }) => {
  await expect(page.locator("html")).toHaveAttribute("lang", "en");
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await page.getByText("Chinese (Simplified)", { exact: true }).click();
  await expect(page.locator("html")).toHaveAttribute("lang", "zh-CN");
  await expect(page.getByRole("button", { name: "存储卷", exact: true })).toBeVisible();
  await page.reload();
  await expect(page.locator("html")).toHaveAttribute("lang", "zh-CN");
  await page.getByRole("button", { name: "设置", exact: true }).click();
  await page.getByText("English", { exact: true }).click();
  await expect(page.locator("html")).toHaveAttribute("lang", "en");
  await expect(page.getByRole("button", { name: "Volumes", exact: true })).toBeVisible();
  await expect(page.locator(".app-title")).toHaveText("DIT Pro");
});
