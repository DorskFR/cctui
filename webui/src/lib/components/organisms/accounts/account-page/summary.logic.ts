import type { AccountProvider } from '#lib/queries/index.ts';
import type { ToolPolicy } from '@bindings/ToolPolicy';
import { hooksOf } from './tool-policy.logic';

export function modelSummary(p: Pick<AccountProvider, 'model_aliases' | 'models'>): string {
	const aliases = Object.keys(p.model_aliases ?? {});
	if (aliases.length) return aliases.join(', ');
	return (p.models ?? []).map((mo) => mo.label || mo.model).join(', ');
}

export function guardRuleCount(p: ToolPolicy | undefined): number {
	return p ? p.terms.length + p.patterns.length + p.protected_owners.length : 0;
}

export const hookCount = (p: ToolPolicy | undefined): number => hooksOf(p).length;

export type SettingsTarget = 'env' | 'guard' | 'tokens';
