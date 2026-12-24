import { afterAll, expect, it } from 'vitest';
import type { LaunchPreset } from '@bindings/LaunchPreset';
import type { LaunchPresetRequest } from '@bindings/LaunchPresetRequest';
import {
	emptyForm,
	formFromPreset,
	formProblems,
	hasProblems,
	isDispatcherTarget,
	isGuarded,
	isSchedule,
	requestFromForm,
	requestFromPreset,
	timezoneOptions,
	withEnabled,
	type PresetForm
} from './presetForm';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const MODES = ['ask', 'auto', 'yolo', 'whip'] as const;
const YES_NO = [true, false];

const preset = (over: Partial<LaunchPreset> = {}): LaunchPreset => ({
	id: 'p', user_id: 'u', name: 'Report', prompt: 'Do it', machine_id: 'm1', working_dir: '/w', adapter_id: 'codex',
	model: 'gpt', permission_mode: 'auto', account_id: 'a1', pool_id: null, no_account: false, dispatcher_id: null,
	profile: null, external_sources: true, fresh_secs: 900, on_stale: 'new', max_batch: 4, cron: '0 7 * * 1-5',
	timezone: 'Asia/Tokyo', enabled: true, overlap: 'skip', next_fire_at: null, last_fire_at: null,
	then_preset_id: 'p2', notify_url: null, env_keys: ['KEY'],
	template: {
		effort: 'high', service_tier: 'fast', label_ids: ['l'], context: { items: ['c'], auto: true },
		profile_id: 'prof', auto_archive: true, attachment_names: ['f.md']
	},
	created_at: '', updated_at: '', ...over
});
const container = (over: Partial<LaunchPreset> = {}) => preset({
	machine_id: null, working_dir: null, adapter_id: null, model: null, permission_mode: null, account_id: null,
	dispatcher_id: 'd', profile: 'review', notify_url: 'https://x', template: {}, ...over
});

// A preset sends back what it holds, less what only the server sets; the switch changes `enabled`
// alone. Opening and saving it unedited changes nothing, stored env kept by name. Machine presets with
// every account pick, mode, repeat and template size, and container ones.
it('saves an unedited preset as it was', () => {
	const picks = [
		{ account_id: 'a1' }, { account_id: null }, { account_id: null, pool_id: 'pl' }, { account_id: null, no_account: true }
	];
	const bare = { effort: null, service_tier: null, label_ids: [], context: null, auto_archive: false, attachment_names: [] };
	const crons = [null, '0 * * * *', '5 * * * *', '30 9 * * *', '0 7 * * 1-5', '0 7 * * 0,6', '*/5 * * * *', '0 0 1 * *'];
	const all = crons.flatMap((cron) => YES_NO.flatMap((enabled) => [
		container({ cron, enabled }),
		...picks.flatMap((pick) => [null, ...MODES].flatMap((permission_mode) => [
			preset({ ...pick, permission_mode, cron, enabled }),
			preset({ ...pick, permission_mode, cron, enabled, model: null, env_keys: [], template: bare })
		]))
	]));
	for (const p of all) {
		const { id, user_id, next_fire_at, last_fire_at, created_at, updated_at, ...body } = p;
		void [id, user_id, next_fire_at, last_fire_at, created_at, updated_at];
		const sorted = (o: object) => Object.entries(o).sort(([a], [b]) => (a < b ? -1 : 1));
		const plain = { ...body, env_keys: null, env: null };
		same(p, sorted(requestFromPreset(p)), sorted(plain));
		for (const enabled of YES_NO) same(p, sorted(withEnabled(p, enabled)), sorted({ ...plain, enabled }));
		same(p, [isSchedule(p), isDispatcherTarget(p)], [p.cron !== null, p.dispatcher_id !== null]);
		const form = formFromPreset(p, 'Europe/Paris');
		same(p, form.timezone, p.cron === null ? 'Europe/Paris' : 'Asia/Tokyo');
		const kept = sorted({ ...body, env_keys: p.env_keys, env: {} });
		const byKey = (r: LaunchPresetRequest) => sorted({ ...r, template: r.template && { ...bare, profile_id: undefined, ...p.template, ...r.template } });
		const want = sorted({ ...Object.fromEntries(kept), template: { ...bare, profile_id: undefined, ...p.template } });
		same(p, byKey(requestFromForm(form, { schedule: p.cron !== null, base: p })), want);
	}
	same('no target', [isDispatcherTarget(null), isDispatcherTarget(undefined)], [false, false]);
	settle();
});

const filled = (): PresetForm => {
	const form = emptyForm({ machine_id: 'm1', timezone: 'UTC' });
	form.spawn.name = 'n';
	form.spawn.prompt = 'p';
	return form;
};

// Every missing field is named, each by itself: name, prompt and env always, the machine's fields
// unless a dispatcher runs it, a guarded mode when others may start it. Every combination.
it('names what is missing', () => {
	const dirs: [string, string | undefined][] = [
		['', 'required'], [' ', 'required'], ['/w', undefined], [' ~ ', undefined], ['~/w', undefined], ['~w', 'absolute'], ['w', 'absolute']
	];
	for (const name of ['n', ' '])
		for (const prompt of ['p', '\n'])
			for (const key of ['', 'KEY', 'a key'])
				for (const machine_id of ['m', ''])
					for (const [working_dir, dir] of dirs)
						for (const harness of ['codex', ''])
							for (const permission_mode of [null, ...MODES, 'plan'])
								for (const dispatcher of YES_NO)
									for (const external of YES_NO) {
										const form = filled();
										form.spawn = { ...form.spawn, name, prompt, machine_id, working_dir };
										form.kit = { ...form.kit, harness, permission_mode };
										form.env = [{ key, value: 'v' }];
										const guarded = permission_mode === 'ask' || permission_mode === 'auto';
										const mine = !dispatcher;
										const want = JSON.parse(JSON.stringify({
											name: name === 'n' ? undefined : 'required',
											prompt: prompt === 'p' ? undefined : 'required',
											env: key === 'a key' ? 'invalid' : undefined,
											machine: mine && !machine_id ? 'required' : undefined,
											working_dir: mine ? dir : undefined,
											adapter: mine && !harness ? 'required' : undefined,
											permission_mode: mine && external && !guarded ? 'guarded' : undefined
										}));
										const got = formProblems(form, { schedule: false, dispatcher, external });
										same([form, dispatcher, external], got, want);
										same([form, dispatcher, external], hasProblems(got), JSON.stringify(want) !== '{}');
									}
	for (const mode of [null, ...MODES]) same(mode, isGuarded(mode), mode === 'ask' || mode === 'auto');
	settle();
});

// The repeat is checked only as a schedule, and only by the fields its kind shows.
it('checks the repeat', () => {
	for (const kind of ['hourly', 'daily', 'weekdays', 'weekly', 'custom'] as const)
		for (const time of ['07:00', '25:00', ''])
			for (const weekdays of [[], [1]])
				for (const custom of ['0 9 * * *', '0 9 * *', ''])
					for (const schedule of YES_NO) {
						const form = { ...filled(), repeat: { kind, time, weekdays, custom } };
						const timed = schedule && kind !== 'hourly' && kind !== 'custom';
						const cron = custom === '' ? { kind: 'empty' } : { kind: 'fields', count: 4 };
						same([kind, time, weekdays, custom, schedule], formProblems(form, { schedule }), {
							...(schedule && kind === 'custom' && custom.length !== 9 ? { cron } : {}),
							...(timed && time !== '07:00' ? { time: 'invalid' } : {}),
							...(timed && kind === 'weekly' && !weekdays.length ? { weekdays: 'required' } : {})
						});
					}
	settle();
});

// A saved form sends its own fields trimmed, blank as the default; at most one account pick, no
// account before pool before account; an unknown mode is none; outside a schedule the repeat is left
// alone; what the form does not show stays as stored. Every combination, new and over a preset.
it('saves an edited form', () => {
	const stored = preset();
	for (const base of [null, stored, container()])
		for (const schedule of YES_NO)
			for (const external of YES_NO)
				for (const no_account of YES_NO)
					for (const pool_id of [null, 'pl'])
						for (const account_id of [null, 'a2'])
							for (const text of [null, ' ', ' x '])
								for (const permission_mode of [null, 'whip', 'plan'])
									for (const items of [[], ['i']])
										for (const auto of YES_NO) {
											const form = filled();
											form.spawn = {
												...form.spawn, name: ' New ', prompt: ' keep ', working_dir: text ?? '', machine_id: text ? 'm2' : '',
												labels: ['l2'], context_items: items, context_auto: auto, auto_archive: auto
											};
											form.kit = {
												harness: text ? 'goose' : '', account_id, pool_id, no_account, model_alias: text, effort: text, service_tier: text, permission_mode
											};
											form.env = [{ key: ' A ', value: '1' }, { key: 'B', value: '', stored: true }];
											form.enabled = false;
											form.timezone = text ? 'Asia/Tokyo' : '';
											const x = text?.trim() || null;
											const pick = no_account ? 'none' : pool_id ? 'pool' : 'account';
											const target = base?.dispatcher_id ? {} : {
												machine_id: text ? 'm2' : null, working_dir: x, adapter_id: text ? 'goose' : null, model: x,
												permission_mode: permission_mode === 'whip' ? 'whip' : null,
												account_id: pick === 'account' ? account_id : null,
												pool_id: pick === 'pool' ? pool_id : null,
												no_account,
												template: {
													...(base?.template ?? {}), effort: x, service_tier: x, label_ids: ['l2'],
													context: auto || items.length ? { items, auto } : null, auto_archive: auto,
													attachment_names: base ? ['f.md'] : []
												}
											};
											const rest = base ? requestFromPreset(base) : {
												machine_id: null, working_dir: null, adapter_id: null, model: null, permission_mode: null, account_id: null,
												pool_id: null, no_account: false, dispatcher_id: null, profile: null, external_sources: false, fresh_secs: null,
												on_stale: null, max_batch: null, cron: null, timezone: null, enabled: null, overlap: null,
												then_preset_id: null, notify_url: null, template: null
											};
											const want: Record<string, unknown> = {
												...rest, ...target, name: 'New', prompt: ' keep ', env_keys: ['A', 'B'], env: { A: '1' },
												...(schedule ? { cron: '0 9 * * *', timezone: text ? 'Asia/Tokyo' : null, enabled: false, overlap: 'skip' } : {}),
												...(external ? { external_sources: true } : {})
											};
											const got = requestFromForm(form, { schedule, base, external }) as unknown as Record<string, unknown>;
											const keys = [...new Set([...Object.keys(got), ...Object.keys(want)])].sort();
											same([base?.id, schedule, external, form.kit, form.spawn], keys.map((k) => [k, got[k]]), keys.map((k) => [k, want[k]]));
										}
	settle();
});

// A blank form starts daily, skipping overlaps, switched on, in the home directory; UTC leads the
// time zones, each named once, the current one always among them.
it('starts blank', () => {
	for (const machine_id of [undefined, 'm'])
		for (const adapter_id of [undefined, '', 'codex']) {
			const form = emptyForm({ machine_id, adapter_id, timezone: 'Asia/Tokyo' });
			const harness = adapter_id || 'claude-code';
			same([machine_id, adapter_id], [form.spawn.machine_id, form.spawn.working_dir, form.spawn.adapter_id, form.kit.harness], [machine_id ?? '', '~', harness, harness]);
			same([machine_id, adapter_id], [form.repeat.kind, form.timezone, form.overlap, form.enabled, form.env], ['daily', 'Asia/Tokyo', 'skip', true, []]);
		}
	const empty = formFromPreset(preset({
		machine_id: null, working_dir: null, adapter_id: null, timezone: '', env_keys: undefined, template: undefined
	} as unknown as Partial<LaunchPreset>), 'Europe/Paris');
	same('bare', [empty.spawn.machine_id, empty.spawn.working_dir, empty.kit.harness, empty.timezone, empty.env], ['', '', 'claude-code', 'UTC', []]);
	same('bare', [empty.spawn.labels, empty.spawn.context_items, empty.spawn.context_auto, empty.spawn.auto_archive], [[], [], false, false]);
	for (const zones of [[], ['UTC'], ['Europe/Paris', 'UTC', 'Asia/Tokyo']])
		for (const current of ['', 'UTC', 'Asia/Tokyo', 'Mars/Base']) {
			const rest = [...new Set([...zones, current])].filter((z) => z && z !== 'UTC').sort();
			same([zones, current], timezoneOptions(zones, current), ['UTC', ...rest]);
		}
	settle();
});
