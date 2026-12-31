import { describe, expect, it } from "vitest";
import { lendHere } from "./lending";

const session = { id: "s-1", machine_id: "m-1" };
const at = (session_id: string | null, app = "demo", machine_id = "m-1", runs = true) => [
  { app, machine_id, session_id, runs },
];

describe("lendHere", () => {
  it("is absent where the app doesn't run", () => {
    expect(lendHere(undefined, "demo", session)).toBe("absent");
    expect(lendHere(at(null, "demo", "m-2"), "demo", session)).toBe("absent");
    expect(lendHere(at(null, "other"), "demo", session)).toBe("absent");
    expect(lendHere(at(null), "demo", undefined)).toBe("absent");
  });

  it("is silent where it is set up and doesn't answer", () => {
    expect(lendHere(at(null, "demo", "m-1", false), "demo", session)).toBe("silent");
    expect(lendHere(at(null, "demo", "m-2", false), "demo", session)).toBe("absent");
  });

  it("tells who has it", () => {
    expect(lendHere(at(null), "demo", session)).toBe("free");
    expect(lendHere(at("s-1"), "demo", session)).toBe("mine");
    expect(lendHere(at("s-2"), "demo", session)).toBe("elsewhere");
  });

  it("keeps two apps apart", () => {
    const both = [...at("s-2", "other"), ...at("s-1")];
    expect(lendHere(both, "demo", session)).toBe("mine");
    expect(lendHere(both, "other", session)).toBe("elsewhere");
  });
});
