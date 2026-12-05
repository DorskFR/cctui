import type { AccountProvider } from '#lib/queries/index.ts';
import type { ToolPolicy } from '@bindings/ToolPolicy';
import { hooksOf } from './tool-policy.logic';
import type { AccountSubPage } from './account-nav.logic';

export function modelSummary(p: Pick<AccountProvider, 'model_aliases' | 'models'>): string {
	const aliases = Object.keys(p.model_aliases ?? {});
	if (aliases.length) return aliases.join(', ');
	return (p.models ?? []).map((mo) => mo.label || mo.model).join(', ');
}

export function guardRuleCount(p: ToolPolicy | undefined): number {
	return p ? p.terms.length + p.patterns.length + p.protected_owners.length : 0;
}

export const hookCount = (p: ToolPolicy | undefined): number => hooksOf(p).length;

/** Env is any owner's; guard, hooks and tokens need an unmanaged account, tokens the feature too. */
export function subPageOpen(
	sub: AccountSubPage,
	a: { owned: boolean; managed: boolean; tokens: boolean }
): boolean {
	if (!a.owned) return false;
	if (sub === 'env') return true;
	if (a.managed) return false;
	return sub !== 'tokens' || a.tokens;
}
