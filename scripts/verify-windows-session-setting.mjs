import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const option = process.argv[3] ?? "1";
if (!["1", "5"].includes(option)) throw Error("Unknown startup option");

let endpoint;
const until = Date.now() + 12000;
while (!endpoint && Date.now() < until) {
  try {
    const [port] = (
      await readFile(join(process.argv[2], "DevToolsActivePort"), "utf8")
    ).split(/\r?\n/);
    const targets = await (
      await fetch(`http://127.0.0.1:${Number(port)}/json/list`)
    ).json();
    endpoint = targets.find((tab) => tab.type === "page");
  } catch {
    // The test browser is starting.
  }
  if (!endpoint) await wait(300);
}
if (!endpoint) throw Error("No test page opened in the isolated browser");
const url = new URL(endpoint.webSocketDebuggerUrl);
if (url.hostname !== "127.0.0.1")
  throw Error("The test only uses the loopback browser");
const socket = new WebSocket(url);
await new Promise((resolve, reject) => {
  socket.addEventListener("open", resolve, { once: true });
  socket.addEventListener("error", reject, { once: true });
});
try {
  socket.send(
    JSON.stringify({
      id: 100,
      method: "Page.navigate",
      params: { url: "chrome://settings/onStartup" },
    }),
  );
  await wait(1000);
  for (let id = 1; id < 30; id++) {
    const evaluated = new Promise((resolve) =>
      socket.addEventListener("message", function reply(event) {
        const response = JSON.parse(event.data);
        if (response.id === id) {
          socket.removeEventListener("message", reply);
          resolve(response);
        }
      }),
    );
    socket.send(
      JSON.stringify({
        id,
        method: "Runtime.evaluate",
        params: {
          expression: `(() => {
          const browse = (root) => {
            for (const element of root.querySelectorAll("*")) {
              if (element.getAttribute("name") === "${option}" &&
                  ["cr-radio-button","controlled-radio-button"].includes(element.localName)) return element;
              if (element.shadowRoot) {
                const child = browse(element.shadowRoot);
                if (child) return child;
              }
            }
          };
          const item = location.href.startsWith("chrome://settings/") && browse(document);
          if (!item) return false;
          item.click();
          return true;
        })()`,
          returnByValue: true,
        },
      }),
    );
    if ((await evaluated).result?.result?.value === true) {
      console.log("Selected native startup option", option);
      await wait(1000);
      process.exitCode = 0;
      break;
    }
    if (id === 29) throw Error("The native startup option was absent");
    await wait(300);
  }
} finally {
  socket.close();
}
