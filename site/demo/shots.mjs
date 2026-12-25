// Takes the pictures of the documentation from the demo stack.
//
//   source site/demo/env.sh && node site/demo/shots.mjs [name...]
//
// `terminal-sessions` needs tmux and the terminal client (CCTUI_BIN, or `cctui` in PATH).
import { createRequire } from 'node:module';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { DIR, FakeDaemon, askStory, registerFixture } from './live-driver.mjs';
import { terminal } from './terminal.mjs';
import { S, UI, api, launch, sleep } from './lib.mjs';

const sharp = createRequire(new URL('../../webui/package.json', import.meta.url))('sharp');
const SITE = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const OUT = resolve(SITE, 'static/shots');
const TABLE = resolve(SITE, 'src/lib/shots.json');
const SCALE = 2;

const button = (page, name) => page.getByRole('button', { name, exact: true }).first();

async function open(page, path, settle = 1200) {
	await page.goto(UI + path, { waitUntil: 'load' });
	await page.locator('main').first().waitFor({ timeout: 20000 });
	await sleep(settle);
}

async function fillLaunch(page) {
	await open(page, '/sessions');
	await page.click('[data-journey="new"]');
	await sleep(900);
	const machine = page.locator('dialog[open] select').first();
	const value = await machine.evaluate((el) => [...el.options].find((o) => o.textContent.includes('workstation'))?.value);
	if (value) await machine.selectOption(value);
	await page.fill('dialog[open] input[placeholder="/home/user/project"]', '/home/alice/cctui-test');
	await page.fill('dialog[open] [data-journey="prompt"]', 'Create a file named hello.txt that contains one short greeting. Then show me its content.');
	await sleep(900);
}

/** Logins of the fixture can't be asked for their usage: the page gets invented windows instead. */
const USED = { 'acme-team': [62, 41], 'acme-ops': [18, 88], 'acme-research': [5, 12] };
async function inventUsage(page) {
	const hours = (n) => new Date(Date.now() + n * 3600_000).toISOString();
	const windows = ([five, week]) => [
		{ key: 'session', kind: 'session', label: '5h', utilization: five, resets_at: hours(2.4), pace: null },
		{ key: 'weekly_all', kind: 'weekly_all', label: 'Weekly (all models)', utilization: week, resets_at: hours(61), pace: null }
	];
	await page.route('**/api/v1/accounts/usage', async (route) => {
		const res = await route.fetch();
		const rows = (await res.json()).map((row) => ({ ...row, windows: windows(USED[row.account_name] ?? [30, 30]) }));
		await route.fulfill({ response: res, json: rows });
	});
	await page.route('**/api/v1/account-pools/usage', async (route) => {
		const res = await route.fetch();
		const pools = (await res.json()).map((pool) => ({
			...pool,
			families: pool.families.map((family) => {
				const used = USED[family.members[0].name] ?? [30, 30];
				const members = family.members.map((m) => ({ ...m, usage_known: true }));
				return {
					...family,
					members,
					windows: windows(used).map((w) => ({
						key: w.key,
						kind: w.kind,
						label: w.label,
						model_display_name: null,
						level_pct: w.utilization,
						expected_pct: w.utilization - 6,
						ratio: 1.1,
						next_reset_at: w.resets_at,
						members: members.map((m) => ({ ...m, utilization: w.utilization, resets_at: w.resets_at })),
						projection: null,
						projection_unavailable: null
					}))
				};
			})
		}));
		await route.fulfill({ response: res, json: pools });
	});
}

/** The box of the open dialog, which itself fills the window. */
const dialogBox = (page) =>
	page.evaluateHandle(() => {
		let box = document.querySelector('dialog[open]');
		while (box.clientWidth > innerWidth * 0.95) box = [...box.children].find((c) => c.clientHeight > 200);
		return box;
	});

/** The open conversation without the list behind it. */
const PANE = { x: 373, y: 0, width: 899, height: 800 };
const section = (page, has) => page.locator('[data-setting-section]').filter({ has }).last();

/** Each entry leaves the page as the picture shows it and returns what to cut out: a locator, a box or nothing. */
const SHOTS = {
	'home-sessions': async ({ page }) => open(page, '/sessions', 2000),
	'sessions-filter': async ({ page }) => {
		await open(page, '/sessions');
		await button(page, 'Filter sections').click();
		await sleep(500);
		return { x: 570, y: 60, width: 660, height: 390 };
	},
	'first-session-form': { height: 900, run: async ({ page }) => {
		await fillLaunch(page);
		await page.locator('dialog[open] [data-journey="prompt"]').blur();
		return dialogBox(page);
	} },
	'profile-editor': { height: 1150, run: async ({ page }) => {
		await fillLaunch(page);
		await page.click('dialog[open] [data-journey="profile-trigger"]');
		await sleep(500);
		await button(page, 'New profile').click();
		await sleep(700);
		return dialogBox(page);
	} },
	'first-session-permission': async ({ page, daemon }) => {
		const asked = daemon.permission(S.s2, 'Write', { file_path: '/home/alice/cctui-test/hello.txt', content: 'Good morning from cctui.\n' });
		asked.catch(() => {});
		await open(page, `/sessions/${S.s2}`, 2000);
		return PANE;
	},
	'waiting-bell': async ({ page, daemon }) => {
		daemon.permission(S.s1, 'Bash', { command: 'cargo test --test orders_pagination', description: 'Run the new test' }).catch(() => {});
		askStory(daemon).catch(() => {});
		await open(page, '/sessions', 1500);
		await page.locator('header button[aria-label*="otification"]').first().click();
		await sleep(900);
		return { x: 730, y: 0, width: 540, height: 400 };
	},
	conversation: async ({ page }) => {
		await open(page, `/sessions/${S.s1}`, 1500);
		await button(page, 'Tools').click();
		await sleep(900);
		await page.getByText('Edit', { exact: true }).last().scrollIntoViewIfNeeded();
		await sleep(600);
		return PANE;
	},
	'search-results': async ({ page }) => {
		await open(page, '/sessions');
		await page.fill('[data-journey="search"] input', 'orders machine=workstation-01 label=backend');
		await sleep(2000);
		await page.keyboard.press('Escape');
		await sleep(500);
	},
	'usage-page': async ({ page }) => open(page, '/', 2500),
	'accounts-pool': async ({ page }) => open(page, '/accounts', 2000),
	'context-page': async ({ page }) => {
		await open(page, '/context');
		await page.getByText('Keep public API shapes stable').first().click();
		await sleep(900);
	},
	'voice-menu': async ({ page }) => {
		await open(page, `/sessions/${S.s1}`, 1500);
		await page.locator('[data-journey="voice-controls"] button').nth(1).click();
		await sleep(600);
		return { ...PANE, y: 260, height: 540 };
	},
	'notification-matrix': async ({ page }) => {
		await open(page, '/settings/notifications', 1500);
		await page.getByRole('button', { name: /^Edit/ }).first().click();
		await sleep(900);
		return dialogBox(page);
	},
	'plugins-admin': async ({ page }) => {
		await open(page, '/settings/instance', 1500);
		return section(page, page.locator('[data-journey="plugins-catalog"]'));
	},
	'enroll-command': async ({ page }) => {
		await open(page, '/settings/users', 1500);
		const make = button(page, 'Create token');
		if (await make.isVisible().catch(() => false)) await make.click();
		await sleep(900);
		// This stack runs beside a normal one, on another port and with a beta.
		await page.locator('[data-journey="enroll-cmd"]').first().evaluate((el) => {
			const texts = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
			while (texts.nextNode()) texts.currentNode.data = texts.currentNode.data.replace(':8788', ':8088').replace(/-beta\.\d+/, '');
		});
		return page.locator('[data-journey="enroll"]').first().locator('xpath=..');
	},
	passkeys: async ({ page, ctx }) => {
		const cdp = await ctx.newCDPSession(page);
		await cdp.send('WebAuthn.enable');
		await cdp.send('WebAuthn.addVirtualAuthenticator', {
			options: { protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true }
		});
		await open(page, '/settings/accounts', 1500);
		const enrol = button(page, 'Enrol');
		await enrol.scrollIntoViewIfNeeded();
		await page.getByPlaceholder('Name this key').fill('Laptop');
		await enrol.click();
		await sleep(6500);
		return section(page, enrol);
	},
	'terminal-sessions': async ({ page }) => {
		await page.setContent(await terminal());
		return page.locator('#terminal');
	},
	'phone-sessions': { mobile: true, run: async ({ page }) => open(page, '/sessions', 2000) }
};

const wanted = process.argv.slice(2);
const names = wanted.length ? wanted : Object.keys(SHOTS);
mkdirSync(OUT, { recursive: true });

const table = JSON.parse(readFileSync(TABLE, 'utf8'));
let failed = 0;
const speech = await api('GET', '/admin/instance/speech');
if (!speech.config.enabled)
	await api('PUT', '/admin/instance/speech', { config: { ...speech.config, enabled: true, base_url: 'https://speech.example.com/v1' } });
const daemon = await new FakeDaemon().connect();
const runner = await new FakeDaemon({ key: 'cctui_m_seed-fixture-ci-runner-02' }).connect();
registerFixture(daemon);
await sleep(3000);
for (const name of names) {
	const entry = SHOTS[name];
	if (!entry) throw new Error(`no picture named ${name}`);
	const { run, mobile = false, height } = typeof entry === 'function' ? { run: entry } : entry;
	for (const p of await api('GET', '/permissions/pending')) daemon.event('permission_resolved', { local_id: p.session_id, request_id: p.request_id });
	const { browser, ctx, page } = await launch({ mobile, scale: SCALE });
	try {
		await page.emulateMedia({ reducedMotion: 'reduce' });
		if (height) await page.setViewportSize({ width: 1280, height });
		await inventUsage(page);
		const target = (await run({ page, ctx, daemon })) ?? page;
		const image = sharp(
			target.width ? await page.screenshot({ clip: target, animations: 'disabled' }) : await target.screenshot({ animations: 'disabled' })
		);
		const size = await image.metadata();
		await image.webp({ quality: 82 }).toFile(`${OUT}/${name}.webp`);
		table[name] = { width: size.width, height: size.height, scale: SCALE };
		console.log(`${name} ${size.width / SCALE}x${size.height / SCALE}`);
	} catch (e) {
		failed++;
		await page.screenshot({ path: `${SITE}/demo/out/${name}.failed.png` }).catch(() => {});
		console.error(`${name}: ${e.message.split('\n')[0]}`);
	}
	for (const id of [S.s1, S.s2, S.s5]) daemon.event('ask_resolved', { local_id: id });
	await browser.close();
}
daemon.close();
runner.close();

const sorted = Object.fromEntries(Object.entries(table).sort(([a], [b]) => a.localeCompare(b)));
writeFileSync(TABLE, `${JSON.stringify(sorted, null, 2)}\n`);
process.exit(failed ? 1 : 0);
