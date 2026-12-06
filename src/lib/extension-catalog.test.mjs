import assert from "node:assert/strict";
import test from "node:test";
import { extensionCatalog, extensionStoreUrl } from "./extension-catalog.ts";

test("each catalog entry opens the matching official store in a supported browser", () => {
  assert.equal(
    new Set(extensionCatalog.map((entry) => entry.id)).size,
    extensionCatalog.length,
  );
  for (const entry of extensionCatalog) {
    const firefox = new URL(extensionStoreUrl(entry, "firefox"));
    assert.equal(firefox.origin, "https://addons.mozilla.org");
    assert.match(firefox.pathname, /^\/firefox\/addon\/[a-z0-9-]+\/$/);
    for (const browser of [
      "chromium",
      "chrome",
      "edge",
      "brave",
      "yandex",
      "vivaldi",
    ]) {
      const chrome = new URL(extensionStoreUrl(entry, browser));
      assert.equal(chrome.origin, "https://chromewebstore.google.com");
      assert.match(chrome.pathname, /^\/detail\/[a-p]{32}$/);
    }
    assert.equal(extensionStoreUrl(entry, "unavailable"), null);
  }
});
