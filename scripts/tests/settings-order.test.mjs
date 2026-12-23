import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import { build } from "vite";

// The store as the app bundles it, talking to a stand-in for the backend.
const calls = [];
let answer = async () => undefined;
globalThis.window = {
  __TAURI_INTERNALS__: {
    invoke(command, args) {
      calls.push(command === "enqueue" ? `enqueue ${args.items[0].url}` : command);
      return answer(command, args);
    },
  },
  setTimeout,
  clearTimeout,
};
const [{ output }] = await build({
  configFile: false,
  logLevel: "silent",
  build: { write: false, minify: false, lib: { entry: fileURLToPath(new URL("../../src/store.ts", import.meta.url)), formats: ["es"] } },
});
const { store } = await import(`data:text/javascript;base64,${Buffer.from(output[0].code).toString("base64")}`);

const add = (url) => store.enqueue([{ url, title: url }], {}, null);
const pause = () => new Promise((resolve) => setTimeout(resolve, 20));

test("a download added right after a settings edit is queued once that edit is saved", async () => {
  calls.length = 0;
  let saved;
  answer = (command, args) =>
    command === "save_settings" ? new Promise((resolve) => (saved = () => resolve({ settings: args.settings, warning: null }))) : Promise.resolve([]);
  store.updateSettings({ outputDir: "D:/New" }, assert.fail);
  const adding = Promise.all([add("first"), add("second")]);
  await pause();
  assert.deepEqual(calls, ["save_settings"], "queued with the settings from before the edit");
  saved();
  await adding;
  assert.deepEqual(calls, ["save_settings", "enqueue first", "enqueue second"]);
});

test("a refused settings save does not hold back the download", async () => {
  calls.length = 0;
  let reported = "";
  answer = async (command) => {
    if (command === "save_settings") throw "The cookies file does not exist.";
    return [];
  };
  store.updateSettings({ outputDir: "D:/Refused" }, (message) => (reported = message));
  await add("third");
  assert.deepEqual(calls, ["save_settings", "enqueue third"]);
  assert.equal(reported, "The cookies file does not exist.");
});

test("a settings save that does not end refuses the download instead of holding it forever", async () => {
  calls.length = 0;
  let saved;
  answer = (command, args) =>
    command === "save_settings" ? new Promise((resolve) => (saved = () => resolve({ settings: args.settings, warning: null }))) : Promise.resolve([]);
  // The store's long waits, shortened.
  window.setTimeout = (run, ms) => setTimeout(run, ms > 1000 ? 30 : ms);
  store.updateSettings({ outputDir: "D:/Stuck" }, assert.fail);
  const refused = await Promise.race([add("stuck").then(() => "added", String), new Promise((resolve) => setTimeout(resolve, 2000, "still waiting"))]);
  window.setTimeout = setTimeout;
  saved();
  await pause();
  assert.match(refused, /still saving your settings/);
  assert.deepEqual(calls, ["save_settings"], "a refused download was added later");
  await add("again");
  assert.deepEqual(calls, ["save_settings", "enqueue again"]);
});

test("a download with no settings edit waiting saves nothing", async () => {
  calls.length = 0;
  answer = async () => [];
  await add("fourth");
  assert.deepEqual(calls, ["enqueue fourth"]);
});
