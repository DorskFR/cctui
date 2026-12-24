import { getPasskey, passkeysSupported, type RequestOptionsJSON } from '@dorsk/kagi';
import type { PasskeyAssertion } from '@bindings/PasskeyAssertion';
import type { PasskeyChallenge } from '@bindings/PasskeyChallenge';
import type { PasskeyTestResult } from '@bindings/PasskeyTestResult';
import { api } from './api';
import { passkeyDismissed } from './passkeys';
import { m } from './paraglide/messages.js';

/** Nobody closes a dialog this fast: there was none, as in an app's web view. */
const NO_DIALOG_MS = 500;

let running: Promise<boolean> | null = null;

/** Ask the person for their passkey, after which the server counts this session
 *  as signed in afresh. False when they closed the dialog. Requests refused at
 *  the same time share one dialog. */
export function confirmWithPasskey(): Promise<boolean> {
	running ??= ask().finally(() => (running = null));
	return running;
}

async function ask(): Promise<boolean> {
	if (!passkeysSupported()) throw new Error(m.step_up_use_browser());
	const challenge = await api.post<PasskeyChallenge>('/passkeys/test/start');
	const opened = Date.now();
	try {
		const credential = await getPasskey(challenge.options as RequestOptionsJSON);
		if (!credential) return false;
		await api.post<PasskeyTestResult>('/passkeys/test/finish', {
			ceremony: challenge.ceremony,
			credential
		} satisfies PasskeyAssertion);
		return true;
	} catch (e) {
		if (passkeyDismissed(e) && Date.now() - opened >= NO_DIALOG_MS) return false;
		if (e instanceof DOMException) throw new Error(m.step_up_use_browser());
		throw e;
	}
}
