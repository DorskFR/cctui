// @vitest-environment happy-dom
import { describe, expect, it } from 'vitest';
import type { AccountUsageEntry, LimitResetEntry, LimitResetStatus } from '#lib/queries/index.ts';
import {
	entryUrgency,
	resetChipText,
	resetChipTitle,
	resetSummary,
	resetUrgency,
	resetsHref,
	worstResetUrgency,
	limitResetClears,
	limitResetHint,
	limitResetLabel,
	limitResetTooltip,
	nextResetToExpire,
	resetReason,
	resetRestores,
	resetTitle
} from './limit-reset';

const status = (extra: Partial<LimitResetStatus> = {}): LimitResetStatus => ({
	kind: 'claude',
	available: false,
	title: null,
	credit_id: null,
	ineligible_reason: null,
	next_available_at: null,
	weekly_resets_at: null,
	...extra
});

const grant = (extra: Partial<LimitResetStatus> = {}): LimitResetStatus =>
	status({
		title: 'Get extra wiggle room to explore Opus 5.5',
		credit_id: 'opus_55_explore',
		next_available_at: '2026-10-23T00:00:00Z',
		resets_left: 2,
		requires_limit: false,
		clears: ['five_hour', 'seven_day'],
		...extra
	});

describe('limitResetLabel', () => {
	it('names the codex credit when there is one', () => {
		expect(limitResetLabel(status({ kind: 'codex', title: 'Full reset (Weekly + 5 hr)' }))).toContain(
			'Full reset (Weekly + 5 hr)'
		);
		expect(limitResetLabel(status())).not.toContain('{');
	});
	it('names the claude grant label when there is one', () => {
		expect(limitResetLabel(grant())).toContain('explore Opus 5.5');
	});
});

describe('limitResetHint', () => {
	it('is empty when the reset is claimable', () => {
		expect(limitResetHint(status({ available: true }))).toBe('');
	});
	it('carries the upstream reason and the next window', () => {
		const hint = limitResetHint(
			status({ ineligible_reason: 'not_at_wall', next_available_at: new Date(Date.now() + 3600_000).toISOString() })
		);
		expect(hint).toContain('not_at_wall');
		expect(hint.split('\n')).toHaveLength(2);
	});
	it('falls back to a generic line', () => {
		expect(limitResetHint(status())).not.toBe('');
	});
	it('shows a cedar grant expiry instead of a next window', () => {
		const hint = limitResetHint(
			grant({ available: false, ineligible_reason: 'tier', next_available_at: '2026-10-23T00:00:00Z' })
		);
		expect(hint).toContain('tier');
		expect(hint).toMatch(/2026|23/);
		expect(hint).not.toContain('{');
	});
	it('says a grant may only be spent at a limit', () => {
		expect(limitResetHint(grant({ requires_limit: true }))).not.toBe(
			limitResetHint(grant({ requires_limit: false }))
		);
		expect(limitResetHint(grant({ requires_limit: false, next_available_at: null }))).not.toContain('{');
	});
});

const entry = (extra: Partial<LimitResetEntry> = {}): LimitResetEntry => ({
	kind: 'claude',
	id: 'opus_55_explore',
	title: 'Get extra wiggle room to explore Opus 5.5',
	restores: ['five_hour', 'seven_day'],
	expires_at: '2026-10-23T00:00:00Z',
	resets_left: 2,
	requires_limit: false,
	usable: true,
	unusable_reason: null,
	...extra
});

describe('resetTitle', () => {
	it('uses the upstream title, and names the at-wall program when there is none', () => {
		expect(resetTitle(entry())).toContain('explore Opus 5.5');
		expect(resetTitle(entry({ id: 'juniper_tide', title: null }))).not.toContain('{');
		expect(resetTitle(entry({ id: 'juniper_tide', title: null }))).not.toBe(
			resetTitle(entry({ id: 'cr_1', title: null }))
		);
	});
});

describe('resetRestores', () => {
	it('names each window once and stays empty when upstream named none', () => {
		expect(resetRestores(entry({ restores: ['five_hour', 'seven_day', 'seven_day_opus'] }))).toBe(
			resetRestores(entry({ restores: ['five_hour', 'seven_day'] }))
		);
		expect(resetRestores(entry({ restores: [] }))).toBe('');
	});
});

describe('resetReason', () => {
	it('is empty for a usable entry and names the upstream reason otherwise', () => {
		expect(resetReason(entry())).toBe('');
		const paused = resetReason(entry({ usable: false, unusable_reason: 'paused' }));
		expect(paused).toContain('paused');
		expect(paused).not.toContain('{');
	});
	it('adds the at-a-limit rule and falls back to a generic line', () => {
		const strict = resetReason(entry({ usable: false, unusable_reason: null, requires_limit: true }));
		expect(strict.split('\n')).toHaveLength(1);
		expect(strict).not.toContain('{');
		expect(resetReason(entry({ usable: false, unusable_reason: null, requires_limit: false }))).not.toBe('');
	});
});

describe('nextResetToExpire', () => {
	it('picks the soonest expiry even when a later one sorts first', () => {
		const soon = entry({ id: 'soon', expires_at: '2026-10-23T00:00:00Z' });
		const late = entry({ id: 'late', expires_at: '2026-10-30T00:00:00Z' });
		expect(nextResetToExpire([late, soon])?.id).toBe('soon');
	});
	it('prefers a dated entry, else falls back to the first', () => {
		const undated = entry({ id: 'juniper_tide', expires_at: null });
		const dated = entry({ id: 'dated' });
		expect(nextResetToExpire([undated, dated])?.id).toBe('dated');
		expect(nextResetToExpire([undated])?.id).toBe('juniper_tide');
		expect(nextResetToExpire([])).toBe(null);
	});
});

describe('limitResetTooltip', () => {
	it('names the next reset and its date when a claim is available', () => {
		const text = limitResetTooltip([entry()], status({ available: true, title: 'x' }));
		expect(text).toContain('explore Opus 5.5');
		expect(text).toMatch(/2026|23/);
		expect(text).not.toContain('{');
		expect(text.split('\n')).toHaveLength(1);
	});

	it('counts the resets beyond the one it names', () => {
		const two = [entry({ id: 'a' }), entry({ id: 'b', expires_at: '2026-10-30T00:00:00Z' })];
		const text = limitResetTooltip(two, status({ available: true }));
		expect(text).toContain('1');
		expect(text.split('\n')).toHaveLength(2);
		expect(limitResetTooltip([entry()], status({ available: true }))).not.toContain('+');
	});

	it('still names the next reset when nothing is claimable, and keeps the reason', () => {
		const text = limitResetTooltip(
			[entry({ usable: false, unusable_reason: 'paused' })],
			status({ available: false, ineligible_reason: 'not_at_wall' })
		);
		expect(text).toContain('explore Opus 5.5');
		expect(text).toContain('not_at_wall');
		expect(text).not.toContain('{');
	});

	it('falls back to the button label with no entries', () => {
		expect(limitResetTooltip([], status({ available: true }))).toBe(
			limitResetLabel(status({ available: true }))
		);
		expect(limitResetTooltip([], null)).toBe('');
	});
});

describe('limitResetClears', () => {
	it('names the windows a claim refills, once each', () => {
		const text = limitResetClears(grant({ clears: ['five_hour', 'seven_day', 'seven_day_opus'] }));
		expect(text).not.toContain('{');
		expect(text.split('+')).toHaveLength(2);
	});
	it('is empty when upstream named no window', () => {
		expect(limitResetClears(status())).toBe('');
		expect(limitResetClears(grant({ clears: [] }))).toBe('');
	});
});

const NOW = Date.parse('2026-12-02T00:00:00Z');
const HOUR = 3_600_000;
const must = <T>(v: T | null): T => {
	if (v === null) throw new Error('expected a value');
	return v;
};
const at = (hours: number) => new Date(NOW + hours * HOUR).toISOString();

const row = (resets: LimitResetEntry[], extra: Partial<AccountUsageEntry> = {}): AccountUsageEntry => ({
	account: 'acct-1',
	account_name: 'dev1',
	account_emoji: null,
	header_pin: true,
	account_id: 'prov-1',
	provider: 'openai',
	usage: null,
	windows: [],
	age_secs: 0,
	limit_reset: null,
	limit_resets: resets,
	...extra
});

const codex = (extra: Partial<LimitResetEntry> = {}) =>
	entry({
		kind: 'codex',
		id: 'cr_1',
		title: 'Full reset (Weekly + 5 hr)',
		restores: ['five_hour', 'seven_day'],
		resets_left: null,
		requires_limit: null,
		...extra
	});

describe('resetUrgency', () => {
	it('is red within 24h, amber within the threshold, none beyond it', () => {
		expect(resetUrgency(23 * HOUR, 7)).toBe('imminent');
		expect(resetUrgency(24 * HOUR, 7)).toBe('imminent');
		expect(resetUrgency(2 * 24 * HOUR, 7)).toBe('soon');
		expect(resetUrgency(7 * 24 * HOUR, 7)).toBe('soon');
		expect(resetUrgency(8 * 24 * HOUR, 7)).toBe('none');
	});
	it('follows the configured threshold', () => {
		expect(resetUrgency(10 * 24 * HOUR, 14)).toBe('soon');
		expect(resetUrgency(3 * 24 * HOUR, 2)).toBe('none');
	});
	it('never warns without an expiry or once expired', () => {
		expect(resetUrgency(null, 7)).toBe('none');
		expect(resetUrgency(-HOUR, 7)).toBe('none');
	});
});

describe('resetSummary', () => {
	it('is null when nothing is claimable', () => {
		expect(resetSummary([row([])], NOW, 7)).toBeNull();
		expect(resetSummary([], NOW, 7)).toBeNull();
	});

	it('amber chip for a reset expiring in 2 days, named on hover', () => {
		const s = resetSummary([row([codex({ expires_at: at(48) })])], NOW, 7);
		expect(s?.urgency).toBe('soon');
		expect(s?.count).toBe(1);
		expect(resetChipText(must(s))).toBe('1 reset · 2d 0h');
		expect(resetChipTitle(must(s)).split('\n')[0]).toBe('Full reset (Weekly + 5 hr)');
		expect(resetChipTitle(must(s))).toContain('reset expires in 2d 0h');
	});

	it('red chip within 24h', () => {
		const s = resetSummary([row([codex({ expires_at: at(5) })])], NOW, 7);
		expect(s?.urgency).toBe('imminent');
		expect(resetChipText(must(s))).toBe('1 reset · 5h00');
	});

	it('beyond 7 days the chip stays muted but still names the expiry in days', () => {
		const s = resetSummary([row([codex({ expires_at: at(24 * 9 + 5) })])], NOW, 7);
		expect(s?.urgency).toBe('none');
		expect(resetChipText(must(s))).toBe('1 reset · 9d');
		const far = resetSummary([row([codex({ expires_at: at(24 * 90) }), codex({ id: 'cr_2', expires_at: at(24 * 120) })])], NOW, 7);
		expect(resetChipText(must(far))).toBe('2 resets · 90d');
		expect(resetChipTitle(must(far))).toContain('2 resets · next expires in 90d');
	});

	it('no-expiry resets get the count and never a warning', () => {
		const s = resetSummary([row([codex({ expires_at: null }), codex({ id: 'cr_2', expires_at: null })])], NOW, 7);
		expect(s?.urgency).toBe('none');
		expect(s?.msLeft).toBeNull();
		expect(resetChipText(must(s))).toBe('2 resets');
	});

	it("sums a grant's resets_left and names the soonest expiry", () => {
		const s = resetSummary(
			[
				row([
					entry({ id: 'late', resets_left: 3, expires_at: at(24 * 20) }),
					entry({ id: 'soon', resets_left: 2, expires_at: at(24 * 3) }),
					codex({ id: 'undated', expires_at: null })
				])
			],
			NOW,
			7
		);
		expect(s?.count).toBe(6);
		expect(s?.entry.id).toBe('soon');
		expect(s?.urgency).toBe('soon');
	});

	it('keeps the use-at-limit rule in the tooltip, not the chip', () => {
		const s = resetSummary([row([entry({ requires_limit: true, resets_left: 1, expires_at: at(48) })])], NOW, 7);
		expect(resetChipText(must(s))).toBe('1 reset · 2d 0h');
		expect(resetChipTitle(must(s))).toContain('Only when you hit a limit');
		const counted = resetSummary(
			[row([entry({ requires_limit: true, resets_left: 1, expires_at: at(24 * 30) })])],
			NOW,
			7
		);
		expect(resetChipText(must(counted))).toBe('1 reset · 30d');
		expect(resetChipTitle(must(counted))).toContain('Only when you hit a limit');
	});

	it('ignores the at-wall program and already expired entries', () => {
		const wall = entry({ id: 'juniper_tide', title: null, expires_at: at(2), requires_limit: true, resets_left: null });
		expect(resetSummary([row([wall])], NOW, 7)).toBeNull();
		expect(resetSummary([row([codex({ expires_at: at(-1) })])], NOW, 7)).toBeNull();
	});

	it('survives a usage row without a limit_resets list', () => {
		const bare = { ...row([]), limit_resets: undefined } as unknown as AccountUsageEntry;
		expect(resetSummary([bare], NOW, 7)).toBeNull();
	});

	it('links to the provider Limit resets page', () => {
		const s = resetSummary([row([codex({ expires_at: at(48) })], { account: 'a1', account_id: 'p1' })], NOW, 7);
		expect(resetsHref(must(s))).toBe('/accounts/a1/providers/p1/resets');
	});
});

describe('entryUrgency', () => {
	it('classifies one entry, never the at-wall program', () => {
		expect(entryUrgency(codex({ expires_at: at(5) }), NOW, 7)).toBe('imminent');
		expect(entryUrgency(codex({ expires_at: at(72) }), NOW, 7)).toBe('soon');
		expect(entryUrgency(codex({ expires_at: null }), NOW, 7)).toBe('none');
		expect(entryUrgency(entry({ id: 'juniper_tide', expires_at: at(5) }), NOW, 7)).toBe('none');
	});
});

describe('worstResetUrgency', () => {
	it('takes the most pressing account', () => {
		const rows = [
			row([codex({ expires_at: at(24 * 30) })]),
			row([codex({ expires_at: at(72) })], { account: 'acct-2', account_id: 'prov-2' }),
			row([codex({ expires_at: at(6) })], { account: 'acct-3', account_id: 'prov-3' })
		];
		expect(worstResetUrgency(rows, NOW, 7)).toBe('imminent');
		expect(worstResetUrgency(rows.slice(0, 2), NOW, 7)).toBe('soon');
		expect(worstResetUrgency(rows.slice(0, 1), NOW, 7)).toBe('none');
		expect(worstResetUrgency(null, NOW, 7)).toBe('none');
	});
});
