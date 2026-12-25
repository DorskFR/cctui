import type { OAuthAccount, SessionBinding } from '#lib/queries/index.ts';
import { providerLabel } from '#lib/providers.ts';

export interface ReloginState {
	accountId: string;
	accountName: string;
	provider: string;
	cause: string | null;
	/** Only the owner can log the account in again; a grantee is told whom to ask. */
	owner: boolean;
	ownerName: string | null;
}

/** The company that refuses the login, not the harness (`openai` runs Codex). */
const PROVIDER_NAMES: Record<string, string> = {
	anthropic: 'Anthropic',
	openai: 'OpenAI',
	fireworks: 'Fireworks',
	google: 'Google'
};

/** The first of the session's bound credentials the provider refused, if any. */
export function reloginState(
	bindings: readonly SessionBinding[],
	accounts: readonly OAuthAccount[],
	meUserId: string | null | undefined
): ReloginState | null {
	for (const b of bindings) {
		const account = accounts.find((a) => a.id === b.account_id);
		const credential = account?.providers.find((p) => p.id === b.credential_id);
		if (!account || !credential?.needs_reauth) continue;
		return {
			accountId: account.id,
			accountName: account.name,
			provider: PROVIDER_NAMES[credential.family] ?? providerLabel(credential.provider),
			cause: credential.last_auth_error,
			owner: !!meUserId && account.user_id === meUserId,
			ownerName: account.user_name
		};
	}
	return null;
}
