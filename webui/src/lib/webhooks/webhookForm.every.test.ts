import { afterAll, expect, it } from 'vitest';
import type { Webhook } from '@bindings/Webhook';
import type { WebhookRequest } from '@bindings/WebhookRequest';
import {
	SIGNATURE_HEADER,
	deliveryUrl,
	emptyForm,
	formFromWebhook,
	formProblems,
	hasProblems,
	hookUrl,
	parseRate,
	parseUsd,
	parseWindow,
	presetChoices,
	requestFromForm,
	withEnabled,
	type WebhookForm
} from './webhookForm';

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

const hook = (over: Partial<Webhook> = {}): Webhook => ({
	id: 'h1', user_id: 'u1', preset_id: 'p1', name: 'Issues', prompt_template: '{{event}}', rate_per_minute: 45, max_usd: null,
	budget_window_hours: 24, enabled: true, created_at: '2026-11-19T00:00:00Z', url: 'https://hooks.example/hooks/h1', ...over
});
const asked = (h: Webhook): WebhookRequest => ({
	preset_id: h.preset_id, name: h.name, prompt_template: h.prompt_template, rate_per_minute: h.rate_per_minute, max_usd: h.max_usd,
	budget_window_hours: h.budget_window_hours, enabled: h.enabled
});
/** What the server takes (hooks::validate), without its two length limits: those it names itself. */
const taken = (r: WebhookRequest): boolean => {
	const [rate, usd, hours] = [r.rate_per_minute ?? 30, r.max_usd, r.budget_window_hours ?? 24];
	return !!r.preset_id && !!r.name.trim() && !!r.prompt_template.trim() && rate >= 1 && rate <= 600 && hours >= 1 && hours <= 720
		&& Number.isInteger(rate) && Number.isInteger(hours) && (usd === null || (usd > 0 && usd <= 100_000));
};

// A webhook opened and saved without a change is asked for exactly as it is stored, and an edit of its
// name leaves the rest alone. Every combination of these stored values, which the server all takes.
it('gives back what it was given', () => {
	const caps = [null, 0.01, 0.005, 1.234, 1e-7, 0.1 + 0.2, 12.5, 99_999.99, 100_000];
	for (const name of ['Issues', 'é 日本', 'a  b']) for (const prompt_template of [' {{event}}\n', '{{payload.a}} 😀', '\tx']) for (const max_usd of caps) {
		for (const rate_per_minute of [1, 30, 600]) for (const budget_window_hours of [1, 24, 720]) for (const enabled of [true, false]) {
			const stored = hook({ name, prompt_template, max_usd, rate_per_minute, budget_window_hours, enabled });
			const form = formFromWebhook(stored);
			same(stored, [formProblems(form), requestFromForm(form)], [{}, asked(stored)]);
			form.name = ' New ';
			same(stored, requestFromForm(form), { ...asked(stored), name: 'New' });
			same(stored, withEnabled(stored, !enabled), { ...asked(stored), enabled: !enabled });
		}
	}
	for (const max_usd of caps) for (const [typed, want] of [['', null], ['5', 5], [' 7.50 ', 7.5]] as const) {
		const form = formFromWebhook(hook({ max_usd }));
		form.max_usd = typed;
		same([max_usd, typed], [formProblems(form), requestFromForm(form).max_usd], [{}, want]);
	}
	settle();
});

// The rate is a whole number from 1 to 600, the window one from 1 to 720, in plain digits with spaces
// around; a cap is an amount in cents up to 100,000 or nothing. Every text of up to four of ten blocks.
it('reads the numbers', () => {
	const whole = (upto: number) => new Map(Array.from({ length: upto }, (_, i) => [String(i + 1), i + 1]));
	const [rates, windows] = [whole(600), whole(720)];
	for (const blocks of sequences(['0', '1', '60', '72', '.', ',', '-', 'e', ' ', '٣'], 4)) {
		const text = blocks.join('');
		const plain = text.trim().replace(/^0+/, '');
		same(text, [parseRate(text), parseWindow(text)], [rates.get(plain) ?? null, windows.get(plain) ?? null]);
		const usd = parseUsd(text);
		if (!text.trim()) same(text, usd, null);
		else if (usd !== undefined) same(text, [usd, /[^0-9. ]/.test(text)], [usd !== null && usd > 0 && usd <= 100_000 ? Number(text) : 'refused', false]);
	}
	for (let n = 1; n <= 730; n++) same(n, [parseRate(n), parseWindow(n)], [n <= 600 ? n : null, n <= 720 ? n : null]);
	const cents = [1, 9, 10, 99, 100, 101, 9_999_999, 10_000_000];
	for (let c = 7; c < 10_000_000; c += 9973) cents.push(c);
	for (const c of cents) {
		const [units, rest] = [Math.floor(c / 100), String(c % 100).padStart(2, '0')];
		same(c, parseUsd(`${units}.${rest}`), Number(`${c}e-2`));
		if (rest.endsWith('0')) same(c, parseUsd(` ${units}.${rest[0]}`), Number(`${c}e-2`));
		if (rest === '00') same(c, parseUsd(String(units)), units);
	}
	for (const bad of ['0', '0.00', '100000.01', '100001', '1.234', '0.005', '1.', '.5', '1e3', '12,50', '$5', '-1', 'NaN', 'Infinity']) same(bad, parseUsd(bad) === undefined, true);
	settle();
});

// Every invalid field is named and no other, and what has no problem the server takes. Every set of the
// six fields, each with four invalid entries.
it('names what is invalid', () => {
	const bad: [keyof WebhookForm, string, [string, string, string, string]][] = [
		['name', 'name', ['', ' ', '\t', '\n ']], ['preset_id', 'preset', ['', '', '', '']], ['prompt_template', 'template', ['', ' \n', '\t', '  ']],
		['rate_per_minute', 'rate', ['0', '601', '', '1.5']], ['max_usd', 'budget', ['0', '100000.01', '1.234', 'ten']], ['budget_window_hours', 'window', ['0', '721', '', '-1']]
	];
	for (let set = 0; set < 64; set++) for (let nth = 0; nth < 4; nth++) {
		const form = { ...emptyForm('p1'), name: 'Issues', max_usd: '100000' };
		const broken = bad.filter((_, i) => set & (1 << i));
		for (const [field, , entries] of broken) Object.assign(form, { [field]: entries[nth] });
		const problems = formProblems(form);
		same(form, [Object.keys(problems), hasProblems(problems)], [broken.map(([, name]) => name), broken.length > 0]);
		if (!broken.length) same(form, taken(requestFromForm(form)), true);
	}
	const fresh = { ...emptyForm('p1'), name: ' New ' };
	const { prompt_template: template, ...rest } = requestFromForm(fresh);
	same('new', [!!template.trim(), rest], [true, { preset_id: 'p1', name: 'New', rate_per_minute: 30, max_usd: null, budget_window_hours: 24, enabled: true }]);
	settle();
});

// The presets that take outside events come first, then by name, whatever order they arrive in, and the
// address is the server's own when it is one. Every order of five presets; bases with up to three slashes.
it('orders the presets and shows the address', () => {
	const presets = [['Alpha', true], ['Zeta', true], ['Beta', false], ['Études', false], ['Nightly', false]].map(([name, external_sources]) => ({ name: String(name), external_sources: !!external_sources }));
	for (const order of orders(presets)) {
		const given = order.map((p) => p.name);
		same(given, presetChoices(order).map((p) => p.name), presets.map((p) => p.name));
		same(given, order.map((p) => p.name), given);
	}
	for (const base of ['https://a.example/api/v1', '/api/v1', '']) for (const slashes of ['', '/', '///']) for (const [id, shown] of [['h1', 'h1'], ['h 1', 'h%201'], ['a/b?c', 'a%2Fb%3Fc']]) {
		same([base, slashes, id], deliveryUrl(base + slashes, id), `${base}/hooks/${shown}`);
		for (const url of ['/api/v1/hooks/h1', '', 'httpx://b', 'see https://b']) same([url, base], hookUrl({ id, url }, base + slashes), `${base}/hooks/${shown}`);
		for (const url of ['https://b.example/hooks/h1', 'http://localhost/hooks/h1', 'HTTPS://B/h']) same([url, base], hookUrl({ id, url }, base + slashes), url);
	}
	same('header', SIGNATURE_HEADER.toLowerCase(), 'x-hub-signature-256');
	settle();
});
