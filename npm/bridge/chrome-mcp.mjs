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
const { CdpPage, StdioServerTransport } = await load("third_party/index.js");
const { McpServer } = await load("index.js");
const { BrowserManager } = await load("BrowserManager.js");
const { ServerConfig } = await load("config/ServerConfig.js");
const context = McpContext.prototype;
if (typeof context.closePage !== "function" || typeof context.getPageById !== "function"
    || typeof context.createPagesSnapshot !== "function" || typeof context.newPage !== "function"
    || typeof context.validatePath !== "function" || typeof McpContext.create !== "function"
    || typeof McpServer.from !== "function" || typeof McpServer.prototype.callTool !== "function"
    || typeof CdpPage.prototype._screenshot !== "function") {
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

// Chrome stops drawing a tab that is behind another one or whose window is minimized or
// covered, and a screenshot of it can then hang for three minutes. A running screencast
// keeps the tab drawing without bringing it to the front. It gets a session of its own,
// which leaves a recording the agent started alone and ends this one when it is detached.
const screenshot = CdpPage.prototype._screenshot;
CdpPage.prototype._screenshot = async function (options) {
  const session = await this.createCDPSession();
  try {
    await session.send("Page.startScreencast", { format: "jpeg", quality: 1, maxWidth: 1, maxHeight: 1, everyNthFrame: 1000 });
    return await screenshot.call(this, options);
  } finally {
    // A tab closed meanwhile took the session with it.
    await session.detach().catch(() => {});
  }
};

// MCP starts numbering again at 1 after a restart. Give each page object a
// number in this process's own range, before any snapshot can advertise it.
// The headless Chrome takes the numbers under 2^32, so a call's pageId tells which of the
// two browsers it is for.
const HEADLESS_IDS = 2 ** 32;
const numbered = new WeakSet();
let nextId = randomInt(HEADLESS_IDS, 2 ** 48);
let nextHeadlessId = randomInt(1, 2 ** 31);
const snapshot = context.createPagesSnapshot;
context.createPagesSnapshot = async function () {
  const pages = await snapshot.call(this);
  for (const page of pages) {
    if (!numbered.has(page)) {
      page.id = page.target.browser().process() ? nextHeadlessId++ : nextId++;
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

// A document an agent is still making must not cover the user's screen or take the focus,
// so local files open in a headless Chrome that belongs to this session alone. A second
// server in this process drives it. `background: false`, which agents never passed on
// their own, is left for showing a finished file in the shared window. chrome.rs tells the
// same calls apart, since they must not open that window either. Chrome also takes a bare
// drive path for a file.
const LOCAL_FILE = /^\s*(file|[a-z]):/i;
const HEADLESS_IDLE = 10 * 60_000;
const startServer = McpServer.from;
McpServer.from = async (config, options) => {
  const shared = await startServer(config, options);
  let headless;
  let running = 0;
  let idle;
  const closeHeadless = async () => {
    const closing = headless;
    headless = undefined;
    await (await closing)?.close();
  };
  const callHeadless = async (name, args) => {
    if (!headless) {
      const own = new ServerConfig({ cliArgs: {}, fileArgs: {}, configPath: undefined, resolved: { ...config.resolved,
        autoConnect: false, userDataDir: undefined, headless: true, isolated: true,
        // The headless default, 1889x2045, resembles no screen a document is read on.
        viewport: { width: 1280, height: 900 } } });
      headless = startServer(own, { browserManager: new BrowserManager(own) });
      headless.catch(() => { headless = undefined; });
    }
    clearTimeout(idle);
    running++;
    try {
      return await (await headless).callTool(name, args);
    } finally {
      if (--running === 0) idle = setTimeout(closeHeadless, HEADLESS_IDLE).unref();
    }
  };
  shared.server.server.setRequestHandler("tools/call", async ({ params: { name, arguments: args = {} } }) => {
    const local = LOCAL_FILE.test(args.url);
    if (args.pageId === undefined ? local && name === "new_page" && args.background !== false : args.pageId < HEADLESS_IDS) {
      const result = await callHeadless(name, args);
      if (name === "new_page" && !result.isError) {
        result.content.push({ type: "text", text: "This file is open in a headless Chrome the user can't see." });
      }
      return result;
    }
    if (local && name === "navigate_page") {
      return { isError: true, content: [{ type: "text", text: "Tabs of the shared window don't load local files. Call new_page with this URL instead." }] };
    }
    const result = await shared.callTool(name, args);
    if (name === "list_pages" && headless) {
      const own = await callHeadless(name, args);
      result.content.push({ type: "text", text: "Local files, in the headless Chrome the user can't see:" }, ...own.content);
    }
    return result;
  });
  const close = shared.close;
  shared.close = () => Promise.all([close.call(shared), closeHeadless()]);
  return shared;
};

// Only the shared window's server talks to the client, so the folders the client allows
// for reading and saving files apply to the headless one as well.
const { create } = McpContext;
const { validatePath } = context;
let client;
McpContext.create = (...args) => {
  const made = create(...args);
  client ??= made;
  return made;
};
context.validatePath = function (path) {
  return validatePath.call(client, path);
};

// The stock tool description explicitly prohibits closing the last tab, and the stock
// schema offers the isolated contexts refused above.
const send = StdioServerTransport.prototype.send;
StdioServerTransport.prototype.send = function (message, ...rest) {
  const tool = (name) => message.result?.tools?.find?.((entry) => entry.name === name);
  const close = tool("close_page");
  if (close) close.description = "Close a tab by its current pageId, including the last tab. Check for unsaved work first.";
  const open = tool("new_page");
  if (open) {
    open.description = "Open a new tab and load a URL. A local file (file: URL) loads in a headless Chrome the user can't see, any other URL in the window every session shares.";
    const { properties } = open.inputSchema;
    properties.background.description = "Whether to open the tab without bringing the window to the front. For a local file, false opens it in the shared window for the user to see, not for checking it.";
    delete properties.isolatedContext;
  }
  return send.call(this, message, ...rest);
};

await load("bin/chrome-devtools-mcp.js");
