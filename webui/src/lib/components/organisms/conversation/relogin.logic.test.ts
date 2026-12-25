import { describe, expect, it } from 'vitest';
import type { OAuthAccount, SessionBinding } from '#lib/queries/index.ts';
import { reloginState } from './relogin.logic';

const binding = (credential_id: string, account_id: string): SessionBinding => ({
	family: 'openai',
	credential_id,
	account_id,
	account_name: account_id,
	options: []
});

const account = (id: string, user_id: string, needs_reauth: boolean): OAuthAccount =>
	({
		id,
		name: `name-${id}`,
		user_id,
		user_name: `user-${user_id}`,
		providers: [
			{
				id: `cred-${id}`,
				account_id: id,
				provider: 'openai',
				family: 'openai',
				needs_reauth,
				last_auth_error: needs_reauth ? 'refresh rejected' : null
			}
		]
	}) as unknown as OAuthAccount;

describe('reloginState', () => {
	it('is null while every bound credential is logged in', () => {
		expect(reloginState([binding('cred-a', 'a')], [account('a', 'me', false)], 'me')).toBeNull();
	});

	it('reports the refused credential for its owner', () => {
		expect(reloginState([binding('cred-a', 'a')], [account('a', 'me', true)], 'me')).toEqual({
			accountId: 'a',
			accountName: 'name-a',
			provider: 'OpenAI',
			cause: 'refresh rejected',
			owner: true,
			ownerName: 'user-me'
		});
	});

	it('marks a shared account as not the caller\u2019s', () => {
		const state = reloginState([binding('cred-a', 'a')], [account('a', 'owner', true)], 'grantee');
		expect(state?.owner).toBe(false);
		expect(state?.ownerName).toBe('user-owner');
	});

	it('ignores a flagged account the session is not bound to', () => {
		const accounts = [account('a', 'me', false), account('b', 'me', true)];
		expect(reloginState([binding('cred-a', 'a')], accounts, 'me')).toBeNull();
	});

	it('never treats an unknown caller as the owner', () => {
		expect(reloginState([binding('cred-a', 'a')], [account('a', 'me', true)], null)?.owner).toBe(
			false
		);
	});
});
