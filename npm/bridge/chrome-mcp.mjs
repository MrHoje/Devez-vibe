// Only the dedicated npx child uses this adapter. The pinned MCP uses the same
// closePage method for close_page and for cleanup after a failed new_page.
import { randomInt } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { basename, delimiter, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { pathToFileURL } from "node:url";

function packageRoot() {
  for (const bin of (process.env.PATH ?? "").split(delimiter)) {
    if (basename(bin) !== ".bin") continue;
    const dir = join(bin, "..", "chrome-devtools-mcp");
    const manifest = join(dir, "package.json");
    if (!existsSync(manifest)) continue;
    const pkg = JSON.parse(readFileSync(manifest, "utf8"));
    if (pkg.name === "chrome-devtools-mcp" && pkg.version === "1.12.0") return dir;
  }
  throw new Error("Devez Vibe requires chrome-devtools-mcp 1.12.0.");
}

async function closePage(id) {
  const tab = this.getPageById(id);
  if (tab.getDialog()) throw new Error("The tab has an open dialog. Resolve it before closing the tab.");
  const page = await tab.target.page() ?? await tab.target.asPage();
  if (!page) throw new Error("Cannot identify the tab. Call list_pages to check it.");
  // Puppeteer's default close bypasses beforeunload. Wait for the actual tab,
  // since a successful Page.close reply can also mean a prompt is pending.
  for (let retry = 0; !page.isClosed(); retry++) {
    try {
      await page.close({ runBeforeUnload: true });
      break;
    } catch (error) {
      if (page.isClosed()) return;
      // A failed navigation briefly detaches the initial document while Chrome
      // installs its error page. Retry only that tab, never the selected tab.
      if (retry >= 10 || !error.message.includes("Not attached to an active page")) throw error;
      await delay(50);
    }
  }
  for (let i = 0; i < 40 && !page.isClosed(); i++) {
    if (tab.getDialog()) break;
    await delay(50);
  }
  if (!page.isClosed()) {
    throw new Error("The tab is still open. Check for unsaved work or a confirmation dialog before closing it.");
  }
}

const src = packageRoot();
const load = (file) => import(pathToFileURL(join(src, "build", "src", file)).href);
await load("utils/polyfill.js");
const { McpContext } = await load("McpContext.js");
const { StdioServerTransport } = await load("third_party/index.js");
const context = McpContext.prototype;
if (typeof context.closePage !== "function" || typeof context.getPageById !== "function"
    || typeof context.createPagesSnapshot !== "function" || typeof context.newPage !== "function") {
  throw new Error("Incompatible Chrome MCP page API.");
}
context.closePage = closePage;

// Chrome opens every isolated context in a window of its own, outside the one window
// and the sign-ins all sessions share. An error, since a plain tab would pass for a
// clean one in a sign-in test.
const newPage = context.newPage;
context.newPage = function (background, isolatedContext) {
  if (isolatedContext !== undefined) {
    throw new Error("isolatedContext is not available: every session shares this one Chrome window. Call new_page again without it.");
  }
  return newPage.call(this, background);
};

// MCP starts numbering again at 1 after a restart. Give each page object a
// number in this process's own range, before any snapshot can advertise it.
const numbered = new WeakSet();
let nextId = randomInt(2 ** 32, 2 ** 48);
const snapshot = context.createPagesSnapshot;
context.createPagesSnapshot = async function () {
  const pages = await snapshot.call(this);
  for (const page of pages) {
    if (!numbered.has(page)) {
      page.id = nextId++;
      numbered.add(page);
    }
  }
  return pages;
};
const lookup = context.getPageById;
context.getPageById = function (id) {
  try {
    const page = lookup.call(this, id);
    if (numbered.has(page)) return page;
  } catch (error) {
    if (error.message !== "No page found") throw error;
  }
  throw new Error("Unknown or expired pageId. Call list_pages and verify your tab before using its current ID.");
};

// The stock tool description explicitly prohibits closing the last tab, and the stock
// schema offers the isolated contexts refused above.
const send = StdioServerTransport.prototype.send;
StdioServerTransport.prototype.send = function (message, ...rest) {
  const tool = (name) => message.result?.tools?.find?.((entry) => entry.name === name);
  const close = tool("close_page");
  if (close) close.description = "Close a tab by its current pageId, including the last tab. Check for unsaved work first.";
  delete tool("new_page")?.inputSchema?.properties?.isolatedContext;
  return send.call(this, message, ...rest);
};

await load("bin/chrome-devtools-mcp.js");
