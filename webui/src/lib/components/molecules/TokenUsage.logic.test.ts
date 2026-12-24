// @vitest-environment happy-dom
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { TokenUsage } from '@bindings/TokenUsage';
import { tokenUsageLayout, } from './TokenUsage.logic';

const usage = (over: Partial<TokenUsage> = {}): TokenUsage =>
	({
		tokens_in: 1000,
		tokens_out: 200,
		cache_read_tokens: 5000,
		cache_creation_tokens: 300,
		cost_usd: 1.25,
		...over
	}) as unknown as TokenUsage;

const busted = (reason = 'provider_miss'): TokenUsage =>
	usage({ cache_bust: { lost_tokens: 172_523, lost_usd: 2.98, reason } });

// The degradation itself is CSS (a container query cannot be evaluated in a
// layout-less DOM), so the unit test guards the wiring: the molecule must only
// query host containers that are declared.
const src = (rel: string) => readFileSync(new URL(rel, import.meta.url), 'utf8');
const containerBlock = (css: string, name: string) =>
	css.match(new RegExp(`@container ${name} \\(max-width:[^)]+\\) \\{[\\s\\S]*?\\n\\t\\}`))?.[0] ?? '';

describe('cramped-container degradation', () => {
	const svelte = src('./TokenUsage.svelte');

	it('drops the $ cost as the last step, keeping only Σ', () => {
		const block = svelte.match(/@container sess-card \(max-width: 17em\) \{[\s\S]*?\n\t\}/)?.[0] ?? '';
		expect(block).toMatch(/\.cost \{\s*display: none;/);
		expect(block).not.toContain('.sum-compact-only');
	});

	it('the Σ tooltip carries the full readout', () => {
		expect(svelte).toContain('tokenUsageTitle(usage, layout, { num: compactNum, usd })');
	});

	it('has the hosts that declare those containers', () => {
		expect(src('../organisms/SessionCard.svelte')).toContain('container: sess-card / inline-size;');
		expect(src('../organisms/SessionCard.svelte')).toContain('container: sess-row / inline-size;');
		expect(src('../organisms/conversation/DrawerHeader.svelte')).not.toContain('drawer-head');
	});

	it('renders Σ in the degraded form even when the mount opted out of it', () => {
		expect(tokenUsageLayout(usage(), { showSum: false }).sumMode).toBe('compact-only');
		expect(svelte).toContain('class:sum-compact-only={layout.sumMode === \'compact-only\'}');
	});
});
