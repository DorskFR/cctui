import { afterAll, expect, it } from 'vitest';
import type { NotificationEndpoint } from '@bindings/NotificationEndpoint';
import { emailBody, endpointSummary, hasToken, isServerEndpoint, listedEndpoints, ntfyBody } from './endpoints.logic';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 10) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

/** Every sequence of up to `upto` blocks. */
function sequences<T>(blocks: readonly T[], upto: number): T[][] {
	const out: T[][] = [[]];
	for (let from = 0, n = 0; n < upto; n++) {
		const end = out.length;
		for (; from < end; from++) for (const b of blocks) out.push([...out[from], b]);
	}
	return out;
}

const orders = <T>(list: readonly T[]): T[][] =>
	list.length < 2 ? [[...list]] : list.flatMap((x, i) => orders([...list.slice(0, i), ...list.slice(i + 1)]).map((rest) => [x, ...rest]));

const endpoint = (channel: string, config: unknown, over: Partial<NotificationEndpoint> = {}): NotificationEndpoint => ({
	id: 'e', channel, label: null, config: config as NotificationEndpoint['config'], enabled: true, created_at: '2026-11-16T00:00:00Z', last_ok_at: null, ...over
});

// An ntfy target is offered once it has a server and a topic, with nothing around them and a token only
// when one was typed. Every combination of eight entries per field.
it('writes an ntfy target', () => {
	const typed: [string, string][] = [['', ''], ['  ', ''], ['\n', ''], ['https://ntfy.sh', 'https://ntfy.sh'], [' a ', 'a'], ['b c', 'b c'], ['é日本\t', 'é日本'], ['https://n/', 'https://n/']];
	for (const [url, u] of typed) for (const [topic, t] of typed) for (const [token, k] of typed) {
		const config = k ? { url: u, topic: t, token: k } : { url: u, topic: t };
		same([url, topic, token], ntfyBody({ url, topic, token }), u && t ? { channel: 'ntfy', label: null, config } : null);
	}
	settle();
});

// An address has one @ with something on both sides and no space inside; whatever else the server says.
// Every text of up to five of seven blocks.
it('writes an email address', () => {
	for (const blocks of sequences(['a', 'é', '@', '.', '+', ' ', 'x.org'], 5)) {
		const text = blocks.join('');
		const address = text.trim();
		const sides = address.split('@');
		const fine = sides.length === 2 && sides.every(Boolean) && !address.includes(' ');
		same(text, emailBody(text), fine ? { channel: 'email', label: null, config: { address } } : null);
	}
	settle();
});

// A row shows where it leads and never a token or the secret part of a push address; what is missing or
// of another type shows as nothing. Every pair of six values in each field, for five channels.
it('sums a target up', () => {
	const values = [undefined, null, 7, '', 'x', 'https://n.example//'];
	for (const channel of ['ntfy', 'email', 'web_push', 'in_app', 'odd']) for (const a of values) for (const b of values) {
		const text = (v: unknown) => (typeof v === 'string' ? v : '');
		const row = endpoint(channel, { url: a, topic: b, address: a, token: 'tk_secret', has_token: b });
		const want = channel === 'email' ? text(a) : channel === 'ntfy' && text(a) && text(b) ? `${a === 'x' ? 'x' : 'https://n.example'}/${text(b)}` : '';
		same([channel, a, b], endpointSummary(row), want);
		same([channel, a, b], hasToken(row), false);
	}
	for (const [url, shown] of [['https://push.example/send/s3cret', 'push.example'], ['https://p.example:8443/a?auth=s3cret#x', 'p.example:8443'], ['https://me:s3cret@p.example/', 'p.example'], ['no address', ''], ['', ''], [7, '']]) {
		same(url, endpointSummary(endpoint('web_push', { endpoint: url })), shown);
		same(url, endpointSummary(endpoint('ntfy', { endpoint: url })), '');
	}
	for (const [config, token, server] of [[{ has_token: true }, true, false], [{ has_token: 'true' }, false, false], [{ source: 'env' }, false, true], [{ source: 'ENV' }, false, false], [{ source: true }, false, false], [{}, false, false], [null, false, false], ['env', false, false], [['env'], false, false]] as const) {
		const row = endpoint('ntfy', config);
		same(config, [hasToken(row), isServerEndpoint(row)], [token, server]);
	}
	settle();
});

// The server's own target comes first and hides once switched off; the user's follow by channel and age,
// the switched off ones too. Every order of five rows, each on or off.
it('lists the targets', () => {
	const rows = [endpoint('ntfy', { source: 'env' }, { id: 'env' }), endpoint('email', {}, { id: 'mail' }), endpoint('ntfy', {}, { id: 'old', created_at: '2026-01-02T00:00:00Z' }),
		endpoint('ntfy', {}, { id: 'new', created_at: '2026-10-01T00:00:00Z' }), endpoint('web_push', {}, { id: 'push', created_at: '2025-01-01T00:00:00Z' })];
	for (const order of orders(rows)) for (let off = 0; off < 32; off++) {
		const given = order.map((row) => ({ ...row, enabled: !(off & (1 << rows.indexOf(row))) }));
		const before = given.map((row) => row.id);
		same([before, off], listedEndpoints(given).map((row) => row.id), off & 1 ? ['mail', 'old', 'new', 'push'] : ['env', 'mail', 'old', 'new', 'push']);
		same([before, off], given.map((row) => row.id), before);
	}
	for (const none of [undefined, null, {}, 'x']) same(none, listedEndpoints(none as unknown as NotificationEndpoint[]), []);
	settle();
});
