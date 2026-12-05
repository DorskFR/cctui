import { describe, expect, it } from 'vitest';
import { headerCost, pillCost } from './headerCost';

describe('headerCost', () => {
	it('prefers Langfuse once it has traces', () => {
		expect(headerCost(0, 10, { cost_usd: 2.38, trace_count: 50 })).toEqual({ source: 'langfuse', usd: 2.38 });
		expect(headerCost(1.2, 10, { cost_usd: 2.38, trace_count: 50 })).toEqual({ source: 'langfuse', usd: 2.38 });
	});

	it('falls back to the harness cost when Langfuse has nothing', () => {
		expect(headerCost(0.41, 10, { cost_usd: 0, trace_count: 0 })).toEqual({ source: 'harness', usd: 0.41 });
		expect(headerCost(0.41, 10, null)).toEqual({ source: 'harness', usd: 0.41 });
	});

	it('reads tokens spent at $0 as billed to the plan, not as $0.00', () => {
		expect(headerCost(0, 25_000_000, null)).toEqual({ source: 'plan' });
	});

	it('shows nothing for an empty session', () => {
		expect(headerCost(0, 0, undefined)).toEqual({ source: 'none' });
	});
});

describe('pillCost', () => {
	it('prints the sourced dollars', () => {
		expect(pillCost({ source: 'langfuse', usd: 2.38 }, 10)).toBe('$2.38');
		expect(pillCost({ source: 'harness', usd: 0.41 }, 10)).toBe('$0.41');
	});

	it('falls back to the token total when nothing is billed per token', () => {
		expect(pillCost({ source: 'plan' }, 30_200_000)).toBe('Σ30.2M');
	});

	it('prints nothing for an empty session', () => {
		expect(pillCost({ source: 'none' }, 0)).toBeNull();
	});
});
