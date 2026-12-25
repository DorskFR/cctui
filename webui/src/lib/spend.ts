/** The Langfuse cost as the chip writes it: cents over a dollar, mills under.
 *  Deliberately not `usd()` — most sessions sit under a dollar, where the third
 *  digit is the whole figure. */
export function langfuseCostLabel(costUsd: number): string {
	const cost = Number.isFinite(costUsd) ? costUsd : 0;
	return `$${cost.toFixed(cost >= 1 ? 2 : 3)}`;
}
