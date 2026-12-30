import { describe, expect, it } from "vitest";
import {
  BARGE_IN_RANGE,
  DEFAULT_VOICE,
  END_OF_TURN_RANGE,
  mergeDefaults,
  mergeVoice,
  type MsRange,
  REPLY_DELAY_RANGE,
} from "./settings.svelte";

describe("voice preferences", () => {
  it("defaults when absent", () => {
    expect(mergeDefaults({}).voice).toEqual(DEFAULT_VOICE);
  });

  it("clamps unknown and out-of-range values", () => {
    const v = mergeVoice({
      speed: 9,
      mode: "shout" as never,
      spokenStyle: "loud" as never,
      voice: "  ",
      bargeIn: false,
      autoPlayVoiceNotes: true,
      replyDelayMs: 99_999,
      endOfTurnMs: 2600,
      bargeInMs: 450,
      bargeInLevel: "loud" as never,
    });
    expect(v).toEqual({ ...DEFAULT_VOICE, bargeIn: false, autoPlayVoiceNotes: true });
  });

  it("keeps picked devices and language, drops blanks and unknown languages", () => {
    expect(mergeVoice({ micId: " mic-1 ", speakerId: "", language: "fr" })).toMatchObject({
      micId: "mic-1",
      language: "fr",
    });
    const v = mergeVoice({ speakerId: "  ", language: "de" as never });
    expect(v.speakerId).toBeUndefined();
    expect(v.language).toBe("auto");
  });

  it("plays the sent sound unless switched off", () => {
    expect(mergeVoice({}).sentSound).toBe(true);
    expect(mergeVoice({}).sessions).toEqual([]);
    const work = { id: 'a', name: 'Work', color: 0 };
    const stored = [work, { id: 'a', name: 'Twice', color: 1 }, { id: 'b', name: ' ' }, null, { id: 'c', name: 'Home', color: 6, voice: 'juno' }];
    expect(mergeVoice({ sessions: stored as never }).sessions).toEqual([work, { id: 'c', name: 'Home', color: 1, voice: 'juno' }]);
    expect(mergeVoice({ sentSound: false }).sentSound).toBe(false);
    expect([mergeVoice({}).voiceMute, mergeVoice({ voiceMute: false }).voiceMute]).toEqual([true, false]);
  });

  it("keeps a reply delay within range, zero included", () => {
    expect(mergeVoice({ replyDelayMs: 0 }).replyDelayMs).toBe(0);
    expect(mergeVoice({ replyDelayMs: 2500 }).replyDelayMs).toBe(2500);
    expect(mergeVoice({ replyDelayMs: -1 }).replyDelayMs).toBe(DEFAULT_VOICE.replyDelayMs);
    expect(mergeVoice({ replyDelayMs: 1.5 }).replyDelayMs).toBe(DEFAULT_VOICE.replyDelayMs);
    expect(mergeVoice({ replyDelayMs: "800" as never }).replyDelayMs).toBe(800);
  });

  it("takes every step a slider offers, and keeps what was picked from the few there were", () => {
    const steps = ({ min, max, step }: MsRange) =>
      Array.from({ length: (max - min) / step + 1 }, (_, i) => min + i * step);
    for (const ms of [...steps(END_OF_TURN_RANGE), 1500, 2000, 3000, 4000])
      expect(mergeVoice({ endOfTurnMs: ms }).endOfTurnMs).toBe(ms);
    for (const ms of [...steps(REPLY_DELAY_RANGE), 0, 500, 1000, 2000, 3000, 5000])
      expect(mergeVoice({ replyDelayMs: ms }).replyDelayMs).toBe(ms);
    for (const ms of steps(BARGE_IN_RANGE)) expect(mergeVoice({ bargeInMs: ms }).bargeInMs).toBe(ms);
    expect(steps(BARGE_IN_RANGE)).toEqual(expect.arrayContaining([200, 400, 600, 1000]));
    for (const bargeInMs of [0, 50, 2100, Number.NaN]) expect(mergeVoice({ bargeInMs }).bargeInMs).toBe(400);
  });

  it("has settings for talking over a reply that a page from before them did not", () => {
    const old = mergeVoice({ bargeIn: true, voiceMute: false });
    expect(old).toMatchObject({ bargeIn: true, bargeInMs: 400, bargeInLevel: "normal" });
    expect(old.stopWords).toEqual(["stop", "wait", "hold on", "arrête", "attends"]);
    expect(mergeVoice({ bargeInLevel: "any" }).bargeInLevel).toBe("any");
    expect([old.muteCue, mergeVoice({ muteCue: "none" }).muteCue, mergeVoice({ muteCue: "ring" as never }).muteCue]).toEqual(["say", "none", "say"]);
    expect(mergeVoice({ stopWords: [] }).stopWords, "none, on purpose").toEqual([]);
    expect(mergeVoice({ stopWords: [" Basta ", "", 7, "basta!", "x".repeat(41)] as never }).stopWords).toEqual(["Basta"]);
  });

  it("keeps an end-of-turn pause on its steps, 2 s by default", () => {
    expect(DEFAULT_VOICE.endOfTurnMs).toBe(2000);
    expect(mergeVoice({ endOfTurnMs: 1500 }).endOfTurnMs).toBe(1500);
    expect(mergeVoice({ endOfTurnMs: "4000" as never }).endOfTurnMs).toBe(4000);
    expect(mergeVoice({ endOfTurnMs: 1400 }).endOfTurnMs).toBe(2000);
    expect(mergeVoice({}).endOfTurnMs).toBe(2000);
  });

  it("starts on the mic, and keeps whisper mode for those who had switched it on", () => {
    expect(DEFAULT_VOICE.mode).toBe("mic");
    expect(mergeVoice({ whisper: true }).mode).toBe("whisper");
    expect(mergeVoice({ whisper: true })).not.toHaveProperty("whisper");
    expect(mergeVoice({ whisper: false }).mode).toBe("mic");
    expect(mergeVoice({ whisper: true, mode: "voice" }).mode).toBe("voice");
  });

  it("keeps the speeds voices had only where they can be played", () => {
    const speeds = { juno: 1.5, ryan: 9, harper: "fast", " ": 1 } as unknown as Record<string, number>;
    expect(mergeVoice({ speeds }).speeds).toEqual({ juno: 1.5 });
    expect(mergeVoice({ speeds: {} })).not.toHaveProperty("speeds");
  });

  it("keeps valid choices", () => {
    const v = mergeVoice({ voice: "af_bella", speed: 1.5, mode: "voice", spokenStyle: "verbose", autoSend: true });
    expect(v).toMatchObject({ voice: "af_bella", speed: 1.5, mode: "voice", spokenStyle: "verbose", autoSend: true });
  });
});
