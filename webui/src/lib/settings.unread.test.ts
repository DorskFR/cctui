// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";

const KEY = "cctui_settings";
const stored = {
  version: 1,
  revision: "r7",
  data: {
    sessionList: { sort: "name" },
    macros: { enabled: true, items: [{ id: "m1", title: "Ship", prompt: "ship it" }] },
    secretScrubOutbound: true,
  },
};

type Put = [string, { revision?: string; data: typeof stored.data & { sessionEmojiPrefix: boolean } }];

/** A page of its own: settings are read once per page. */
async function page(cached?: object) {
  vi.resetModules();
  localStorage.clear();
  if (cached) localStorage.setItem(KEY, JSON.stringify(cached));
  const { settings } = await import("./settings.svelte");
  const { auth } = await import("./auth.svelte");
  const { api } = await import("./api");
  auth.isAuthed = true;
  const get = vi.spyOn(api, "get");
  vi.useFakeTimers();
  const put = vi.spyOn(api, "put").mockResolvedValue({ version: 1, revision: "r8", data: {} });
  return { settings, get, put };
}

describe("settings that could not be read", { timeout: 20_000 }, () => {
  afterEach(() => {
    vi.useRealTimers();
    localStorage.clear();
  });

  it("a change goes onto the server's copy, not over it", async () => {
    const { settings, get, put } = await page();
    get.mockRejectedValueOnce(new TypeError("502")).mockResolvedValue(stored);
    await settings.load();

    settings.setSessionEmojiPrefix(true);
    await vi.advanceTimersByTimeAsync(1_000);

    expect(put).toHaveBeenCalledTimes(1);
    const [, body] = put.mock.calls[0] as unknown as Put;
    expect(body.revision).toBe("r7");
    expect(body.data.sessionEmojiPrefix).toBe(true);
    expect(body.data.sessionList.sort).toBe("name");
    expect(body.data.macros.items).toHaveLength(1);
    expect(body.data.secretScrubOutbound).toBe(true);
    expect(settings.state.macros.items[0].title).toBe("Ship");
  });

  it("an old cached copy is not taken for changes made here", async () => {
    const { settings, get, put } = await page({ sessionList: { sort: "created" }, secretScrubOutbound: false });
    get.mockRejectedValueOnce(new TypeError("502")).mockResolvedValue(stored);
    await settings.load();
    expect(settings.state.sessionList.sort).toBe("created");

    settings.setSessionEmojiPrefix(true);
    await vi.advanceTimersByTimeAsync(1_000);

    const [, body] = put.mock.calls[0] as unknown as Put;
    expect(body.data.sessionList.sort).toBe("name");
    expect(body.data.secretScrubOutbound).toBe(true);
  });

  it("nothing is written while the read keeps failing, and the change is saved later", async () => {
    const { settings, get, put } = await page();
    get.mockRejectedValue(new TypeError("offline"));
    await settings.load();
    settings.setSessionEmojiPrefix(true);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(put).not.toHaveBeenCalled();

    get.mockResolvedValue(stored);
    await vi.advanceTimersByTimeAsync(61_000);
    expect(put).toHaveBeenCalledTimes(1);
    const [, body] = put.mock.calls[0] as unknown as Put;
    expect(body.data.sessionEmojiPrefix).toBe(true);
    expect(body.data.macros.items).toHaveLength(1);
  });

  it("reads again by itself after a failure", async () => {
    const { settings, get, put } = await page();
    get.mockRejectedValueOnce(new TypeError("502")).mockResolvedValue(stored);
    await settings.load();
    await vi.advanceTimersByTimeAsync(6_000);
    expect(settings.state.sessionList.sort).toBe("name");
    expect(put).not.toHaveBeenCalled();
  });
});
