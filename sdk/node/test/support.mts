import { McBrowserClient } from "../src/index.mts";
import { FakeMcBrowser } from "./fake-mcbrowser.mts";

export const TOKEN = "test-token-abc123";

/** Start a fake app, point a client at it, and always shut the server down. */
export async function withClient<T>(
  work: (client: McBrowserClient, fake: FakeMcBrowser) => Promise<T>,
): Promise<T> {
  const fake = await new FakeMcBrowser().start();
  try {
    const client = new McBrowserClient({
      token: TOKEN,
      port: fake.port,
      timeoutMs: 5_000,
      env: {},
    });
    return await work(client, fake);
  } finally {
    await fake.stop();
  }
}
