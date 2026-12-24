import { describe, expect, it } from 'vitest';
import { langfuseCostLabel } from '#lib/spend.ts';
import { cacheLossTotals } from '#lib/components/organisms/overview/cache-loss.ts';
import type { DailyCacheLoss } from '#lib/queries/index.ts';
import { parityFixture } from './fixtures';

type Fixture = {
	cacheLossTotals: {
		days: DailyCacheLoss[];
		out: { usd: number; tokens: number; busts: number };
	}[];
	langfuseCostLabel: { costUsd: number; out: string }[];
};

const fx = parityFixture<Fixture>('spend');

describe('spend parity', () => {
	it('cacheLossTotals', () => {
		for (const c of fx.cacheLossTotals) {
			const totals = cacheLossTotals(c.days);
			expect(totals.usd).toBeCloseTo(c.out.usd, 9);
			expect(totals.tokens.total).toBe(c.out.tokens);
			expect(totals.busts).toBe(c.out.busts);
		}
	});

	it('langfuseCostLabel', () => {
		for (const c of fx.langfuseCostLabel) {
			expect(langfuseCostLabel(c.costUsd)).toBe(c.out);
		}
	});
});
