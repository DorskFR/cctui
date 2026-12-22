import { describe, expect, it } from "vitest";
import { DEFAULT_VOICE, mergeDefaults, mergeVoice } from "./settings.svelte";

describe("voice preferences", () => {
  it("defaults when absent", () => {
    expect(mergeDefaults({}).voice).toEqual(DEFAULT_VOICE);
  });

  it("clamps unknown and out-of-range values", () => {
    const v = mergeVoice({
      speed: 9,
      inputMode: "shout" as never,
      spokenStyle: "loud" as never,
      voice: "  ",
      bargeIn: false,
      autoPlayVoiceNotes: true,
      replyDelayMs: 99_999,
      endOfTurnMs: 2500,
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

  it("keeps a reply delay within range, zero included", () => {
    expect(mergeVoice({ replyDelayMs: 0 }).replyDelayMs).toBe(0);
    expect(mergeVoice({ replyDelayMs: 2500 }).replyDelayMs).toBe(2500);
    expect(mergeVoice({ replyDelayMs: -1 }).replyDelayMs).toBe(DEFAULT_VOICE.replyDelayMs);
    expect(mergeVoice({ replyDelayMs: 1.5 }).replyDelayMs).toBe(DEFAULT_VOICE.replyDelayMs);
    expect(mergeVoice({ replyDelayMs: "800" as never }).replyDelayMs).toBe(800);
  });

  it("keeps an end-of-turn pause among its choices, 2 s by default", () => {
    expect(DEFAULT_VOICE.endOfTurnMs).toBe(2000);
    expect(mergeVoice({ endOfTurnMs: 1500 }).endOfTurnMs).toBe(1500);
    expect(mergeVoice({ endOfTurnMs: "4000" as never }).endOfTurnMs).toBe(4000);
    expect(mergeVoice({ endOfTurnMs: 1400 }).endOfTurnMs).toBe(2000);
    expect(mergeVoice({}).endOfTurnMs).toBe(2000);
  });

  it("keeps whisper mode off until it is switched on", () => {
    expect(DEFAULT_VOICE.whisper).toBe(false);
    expect(mergeVoice({ whisper: "yes" as never }).whisper).toBe(false);
    expect(mergeVoice({ whisper: true }).whisper).toBe(true);
  });

  it("keeps valid choices", () => {
    const v = mergeVoice({ voice: "af_bella", speed: 1.5, inputMode: "handsfree", spokenStyle: "verbose", autoSend: true });
    expect(v).toMatchObject({ voice: "af_bella", speed: 1.5, inputMode: "handsfree", spokenStyle: "verbose", autoSend: true });
  });
});
