import type { LangfuseSessionUsage } from '@bindings/LangfuseSessionUsage';
import { compact, usd } from '#lib/format.ts';
import { langfuseCostLabel } from '#lib/spend.ts';

export type HeaderCost =
	| { source: 'langfuse' | 'harness'; usd: number }
	| { source: 'plan' | 'none' };

/** The one cost a session shows: Langfuse once it has traces, else the
 *  harness's own figure, else — tokens spent at $0 — billed to the plan. */
export function headerCost(
	harnessUsd: number,
	totalTokens: number,
	langfuse: Pick<LangfuseSessionUsage, 'cost_usd' | 'trace_count'> | null | undefined
): HeaderCost {
	if (langfuse && langfuse.trace_count > 0) return { source: 'langfuse', usd: Number(langfuse.cost_usd) || 0 };
	if (harnessUsd > 0) return { source: 'harness', usd: harnessUsd };
	if (totalTokens > 0) return { source: 'plan' };
	return { source: 'none' };
}

/** The pill's one figure: the sourced cost when there is one, else Σ tokens. */
export function pillCost(cost: HeaderCost, totalTokens: number): string | null {
	if (cost.source === 'langfuse') return langfuseCostLabel(cost.usd);
	if (cost.source === 'harness') return usd(cost.usd);
	return totalTokens > 0 ? `Σ${compact(totalTokens)}` : null;
}
