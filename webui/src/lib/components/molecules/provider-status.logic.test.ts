import { describe, expect, it } from "vitest";
import type { ProviderStatus } from "#lib/queries/index.ts";
import {
  degraded,
  familyLabel,
  indicatorTone,
  isDegraded,
  worstIndicator,
} from "./provider-status.logic";

const status = (p: Partial<ProviderStatus>): ProviderStatus => ({
  family: "anthropic",
  indicator: "none",
  description: "",
  url: "https://status.claude.com",
  components: [],
  incidents: [],
  ...p,
});

describe("provider status", () => {
  it("treats unknown as neither healthy nor degraded", () => {
    expect(isDegraded("unknown")).toBe(false);
    expect(isDegraded("none")).toBe(false);
    expect(isDegraded("minor")).toBe(true);
    expect(worstIndicator([status({ indicator: "unknown" })])).toBeNull();
    expect(indicatorTone("unknown")).toBeNull();
    expect(indicatorTone(null)).toBeNull();
  });

  it("renders nothing when the fetch never answered", () => {
    // A failed or absent /provider-status leaves `data` undefined; the indicator
    // reads that as unknown, which is not a badge.
    expect(degraded(undefined)).toEqual([]);
    expect(worstIndicator(undefined)).toBeNull();
    expect(indicatorTone(worstIndicator(undefined))).toBeNull();
  });

  it("keeps only the degraded families", () => {
    const list = [
      status({ family: "anthropic", indicator: "none" }),
      status({ family: "openai", indicator: "major" }),
    ];
    expect(degraded(list).map((s) => s.family)).toEqual(["openai"]);
    expect(degraded(undefined)).toEqual([]);
  });

  it("reports the worst indicator across families", () => {
    expect(
      worstIndicator([status({ indicator: "minor" }), status({ indicator: "critical" })]),
    ).toBe("critical");
    expect(worstIndicator([status({ indicator: "minor" }), status({ indicator: "none" })])).toBe(
      "minor",
    );
    expect(worstIndicator([])).toBeNull();
  });

  it("maps severity to a tone", () => {
    expect(indicatorTone("minor")).toBe("warn");
    expect(indicatorTone("major")).toBe("danger");
    expect(indicatorTone("critical")).toBe("danger");
    expect(indicatorTone("none")).toBeNull();
  });

  it("labels the polled families and passes anything else through", () => {
    expect(familyLabel("anthropic")).toBe("Claude");
    expect(familyLabel("openai")).toBe("Codex");
    expect(familyLabel("whatever")).toBe("whatever");
  });
});
