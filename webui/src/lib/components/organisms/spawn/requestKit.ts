import { FOLLOWUP_RELATION } from '#lib/followup.ts';
import { NO_ACCOUNT, poolValue } from './options';

const text = (v: unknown): string => (typeof v === 'string' ? v : '');

/** Who pays for a stored request, as the account picker's value. The server
 *  reads the account first, then "no account", then the pool. */
function accountValue(request: Record<string, unknown>): string {
	if (text(request.account)) return text(request.account);
	if (request.no_account === true) return NO_ACCOUNT;
	return text(request.pool) ? poolValue(text(request.pool)) : '';
}

/** The prefill that opens the form on a stored start request: its kit, profile,
 *  context picks and follow-up link. Fields the request leaves open are absent. */
export function requestPrefill(
	request: Record<string, unknown>,
	harness: string
): Record<string, string> {
	const family = harness === 'codex' ? 'codex' : 'claude';
	const context = (request.context ?? {}) as { items?: unknown; auto?: unknown };
	const items = Array.isArray(context.items) ? context.items : [];
	const parent = request.relation === FOLLOWUP_RELATION ? text(request.parent_session_id) : '';
	const full: Record<string, string> = {
		adapter_id: harness,
		account: accountValue(request),
		account_provider: text(request.provider),
		permission_mode: text(request.permission_mode),
		[`model_${family}`]: text(request.model),
		[`effort_${family}`]: text(request.effort),
		service_tier: text(request.service_tier),
		profile_id: text(request.profile_id),
		context_names: items.filter((i) => typeof i === 'string').join(','),
		context_auto: context.auto === true ? '1' : '',
		...(parent
			? {
					relation: FOLLOWUP_RELATION,
					parent_session_id: parent,
					archive_source: request.archive_source === true ? '1' : '0'
				}
			: {})
	};
	return Object.fromEntries(Object.entries(full).filter(([, v]) => v !== ''));
}
