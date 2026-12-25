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
async function page(cached?: object, storage: "fresh" | "kept" = "fresh") {
  vi.resetModules();
  if (storage === "fresh") localStorage.clear();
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

  it("a first save refused because a row was written meanwhile goes onto that row", async () => {
    const { settings, get, put } = await page();
    const { ApiError } = await import("./api");
    get.mockResolvedValueOnce({ version: 1, data: {} }).mockResolvedValue(stored);
    await settings.load();
    put.mockRejectedValueOnce(new ApiError(428, "nothing was saved"));
    settings.setSessionEmojiPrefix(true);
    await vi.advanceTimersByTimeAsync(1_000);

    expect(put).toHaveBeenCalledTimes(2);
    const [, body] = put.mock.calls[1] as unknown as Put;
    expect(body.revision).toBe("r7");
    expect(body.data.sessionEmojiPrefix).toBe(true);
    expect(body.data.macros.items).toHaveLength(1);
  });

  it("a change made before the first read outlives the page and goes onto the server's copy", async () => {
    const first = await page();
    first.get.mockReturnValue(new Promise(() => {}));
    void first.settings.load();
    first.settings.setSessionEmojiPrefix(true);
    vi.useRealTimers();

    const { settings, get, put } = await page(undefined, "kept");
    get.mockResolvedValue(stored);
    await settings.load();
    await vi.advanceTimersByTimeAsync(1_000);

    const [, body] = put.mock.calls[0] as unknown as Put;
    expect(body.revision).toBe("r7");
    expect(body.data.sessionEmojiPrefix).toBe(true);
    expect(body.data.sessionList.sort).toBe("name");
    expect(settings.saveStatus).toBe("saved");
    vi.useRealTimers();

    const third = await page(undefined, "kept");
    third.get.mockResolvedValue(stored);
    await third.settings.load();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(third.put, "saved once").not.toHaveBeenCalled();
    expect(third.settings.state.sessionEmojiPrefix).toBe(false);
  });

  it("coming back to the page saves a change that failed, and does not drop it", async () => {
    const { settings, get, put } = await page();
    get.mockResolvedValue(stored);
    await settings.load();
    put.mockRejectedValueOnce(new TypeError("offline"));
    settings.setSessionEmojiPrefix(true);
    await vi.advanceTimersByTimeAsync(1_000);
    window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(1_000);

    expect(settings.state.sessionEmojiPrefix).toBe(true);
    expect(settings.saveStatus).toBe("saved");
  });

  it("an earlier version put back is what the page goes on from", async () => {
    const { settings, get, put } = await page();
    const { api } = await import("./api");
    get.mockResolvedValue({ version: 1, revision: "r9", data: {} });
    await settings.load();
    const post = vi.spyOn(api, "post").mockResolvedValue(stored);
    await settings.restore(4);
    expect(post).toHaveBeenCalledWith("/settings/history/4/restore");
    expect(settings.state.sessionList.sort).toBe("name");
    expect(put).not.toHaveBeenCalled();

    settings.setSessionEmojiPrefix(true);
    await vi.advanceTimersByTimeAsync(1_000);
    const [, body] = put.mock.calls[0] as unknown as Put;
    expect(body.revision).toBe("r7");
  });

  it("macros added on two devices at once are both kept", async () => {
    const { settings, get, put } = await page();
    const { ApiError } = await import("./api");
    const macro = (id: string) => ({ ...stored.data.macros.items[0], id, title: id });
    const phone = { ...stored, revision: "r8", data: { ...stored.data, macros: { enabled: true, items: [...stored.data.macros.items, macro("phone")] } } };
    get.mockResolvedValueOnce(stored).mockResolvedValue(phone);
    await settings.load();
    put.mockRejectedValueOnce(new ApiError(409, "settings changed"));
    settings.setMacros([...settings.state.macros.items, { ...settings.state.macros.items[0], id: "desk", title: "desk" }]);
    await vi.advanceTimersByTimeAsync(1_000);

    const [, body] = put.mock.calls[1] as unknown as Put;
    expect(body.data.macros.items.map((m) => m.id)).toEqual(["m1", "phone", "desk"]);
  });

  it("nothing of one user is left for the next one who signs in on the same page", async () => {
    const { settings, get, put } = await page();
    const { auth } = await import("./auth.svelte");
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null, { status: 204 })));
    get.mockResolvedValueOnce(stored).mockResolvedValue({ version: 1, data: {} });
    await settings.load();
    settings.setSessionEmojiPrefix(true);
    auth.logout();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(put).not.toHaveBeenCalled();
    expect(settings.state.macros.items).toEqual([]);

    auth.isAuthed = true;
    await settings.load();
    settings.setSessionList({ sort: "created" });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(put).toHaveBeenCalledTimes(1);
    const [, body] = put.mock.calls[0] as unknown as Put;
    expect(body.revision).toBeUndefined();
    expect(body.data.macros.items).toEqual([]);
    expect(body.data.sessionEmojiPrefix).toBe(false);
    vi.unstubAllGlobals();
  });
});
