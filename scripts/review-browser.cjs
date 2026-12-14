const { chromium, expect } = require("@playwright/test");
const { spawn, execFileSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");
const assert = require("node:assert/strict");
const root = path.resolve(__dirname, "..");
const binary = path.join(root, "target/debug/discord-migration");
fs.mkdirSync(path.join(root, "artifacts"), { recursive: true });
const out = fs.mkdtempSync(path.join(root, "artifacts/review-"));
(async () => {
  const browser = await chromium.launch({ headless: true });
  try {
    for (const scenario of [
      "empty",
      "uncertain",
      "interleaved",
      "restricted",
      "chat",
    ]) {
      const dir = path.join(out, scenario);
      fs.mkdirSync(dir);
      const archive = JSON.parse(
        fs.readFileSync(path.join(root, "fixtures/archive.json")),
      );
      if (scenario === "empty") {
        archive.messages = {};
        archive.attachments = {};
      } else {
        archive.messages["18446744073709551612"].content = {
          state: "available",
          value:
            '<img src=x onerror="window.pwned=1"> A question about backups',
        };
      }
      const source = path.join(dir, "archive.json"),
        plan = path.join(dir, "plan.jsonl");
      fs.writeFileSync(source, JSON.stringify(archive));
      const config = path.join(dir, "config.toml");
      fs.writeFileSync(
        config,
        scenario === "uncertain"
          ? "native_only = true\n"
          : scenario === "interleaved"
            ? '[overrides]\n"18446744073709551613" = "other conversation"\n'
            : scenario === "chat"
              ? 'destination = "chat"\n'
              : "",
      );
      execFileSync(binary, [
        "plan",
        "--archive",
        source,
        "--config",
        config,
        "--output",
        plan,
      ]);
      const server = spawn(binary, [
        "review",
        "--archive",
        source,
        "--plan",
        plan,
        "--journal",
        path.join(dir, "journal"),
        "--port",
        "0",
      ]);
      const url = await new Promise((resolve, reject) => {
        const lines = readline.createInterface({ input: server.stdout });
        lines.once("line", (line) => {
          lines.close();
          resolve(line);
        });
        server.once("error", reject);
        server.once("exit", (code) =>
          reject(new Error(`server exited ${code}`)),
        );
      });
      try {
        const page = await browser.newPage({
          viewport: { width: 1440, height: 1000 },
        });
        const errors = [];
        page.on("pageerror", (e) => errors.push(e.message));
        await page.goto(url);
        await expect(page.locator("#status")).toContainText("Revision");
        if (scenario === "chat") {
          await expect(page.locator("#status")).toContainText(
            "Destination: chat",
          );
          for (const id of ["split", "move", "merge", "rename"]) {
            await expect(page.locator(`#${id}`)).toBeDisabled();
            await expect(page.locator(`#${id}`)).toBeHidden();
          }
        }
        if (scenario === "chat") {
          await expect(page.locator("#destination")).toBeHidden();
          await expect(page.locator("#rename-title")).toBeHidden();
        }
        if (scenario !== "empty") {
          await page.locator(".topic").first().click();
          await page
            .getByText(
              '<img src=x onerror="window.pwned=1"> A question about backups',
              { exact: true },
            )
            .waitFor();
          assert.equal(await page.evaluate(() => window.pwned), undefined);
          assert.equal(await page.locator("#messages img").count(), 0);
        }
        await page.screenshot({
          path: path.join(dir, "desktop.png"),
          fullPage: true,
        });
        await page.setViewportSize({ width: 390, height: 844 });
        await page.screenshot({
          path: path.join(dir, "mobile.png"),
          fullPage: true,
        });
        if (scenario === "interleaved") {
          await page.locator("#messages input[type=checkbox]").first().check();
          await page.locator("#split").click();
          await expect(page.locator("#status")).toContainText("Revision 2");
          assert.equal(await page.locator("#notice").innerText(), "");
          await page.locator("#undo").click();
          await expect(page.locator("#status")).toContainText("Revision 3");
          await page.locator(".topic").first().click();
          await page.locator("#messages input[type=checkbox]").first().check();
          await page.locator("#chunk-size").fill("20");
          await page.locator("#chunk-message").click();
          await expect(page.locator("#status")).toContainText("Revision 4");
          await page.locator(".topic").first().click();
          await expect(page.locator("#messages")).toContainText(
            "Reviewed part 1/",
          );
          await page.screenshot({
            path: path.join(dir, "reviewed-chunks.png"),
            fullPage: true,
          });
        }
        assert.deepEqual(errors, []);
        await page.close();
      } finally {
        server.kill();
        await new Promise((resolve) => server.once("exit", resolve));
      }
    }
  } finally {
    await browser.close();
  }
  console.log(out);
})().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
