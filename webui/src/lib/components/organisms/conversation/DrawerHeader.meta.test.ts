// @vitest-environment happy-dom
import { describe, expect, it } from 'vitest';
import header from './HeaderMeta.svelte?raw';
import host from './DrawerHeader.svelte?raw';
import sub from './HeaderSubtitle.svelte?raw';
import meter from './ContextMeter.svelte?raw';
import en from '../../../../../messages/en.json?raw';
import fr from '../../../../../messages/fr.json?raw';

const markup = header.slice(header.indexOf('</script>'));
const script = header.slice(0, header.indexOf('</script>'));
const css = header.slice(header.indexOf('<style>'));
const pill = markup.slice(markup.indexOf('<ProviderPill'), markup.indexOf('</ProviderPill>'));
const hostMarkup = host.slice(host.indexOf('</script>'), host.indexOf('<style>'));
const subtitle = sub.slice(sub.indexOf('</script>'), sub.indexOf('<style>'));

describe('drawer header subtitle', () => {
	it('puts branch and cwd under the title, not on the pill', () => {
		expect(subtitle).toContain('<WorkingDir');
		expect(subtitle).toContain('m.sessions_branch_title({ branch })');
		expect(subtitle).toContain('<Icon name="git-branch" size={12} label={m.sessions_branch_label()} />');
		for (const s of ['<WorkingDir', 'git-branch']) expect(header, s).not.toContain(s);
	});

	it('nests the subtitle in the title block, so the chevron centres on both lines', () => {
		const block = hostMarkup.slice(hostMarkup.indexOf('<div class="tblock">'));
		expect(block.indexOf('<div class="tline">')).toBeLessThan(block.indexOf('<HeaderSubtitle'));
		expect(block.indexOf('<HeaderSubtitle')).toBeLessThan(block.indexOf('<HeaderMeta'));
		expect(hostMarkup.indexOf('icon="chevron-left"')).toBeLessThan(hostMarkup.indexOf('<div class="tblock">'));
		expect(host).toMatch(/\.tblock \{[^}]*flex-direction: column;/);
	});

	it('drops the folder when it is already the title', () => {
		expect(sub).toContain('const showDir = $derived(headerTitleOf(session) !== session.working_dir);');
		expect(subtitle).toMatch(/\{#if showDir\}\s*<span class="cwd">/);
	});

	it('reads as one muted line on a narrow header: machine · branch · folder leaf', () => {
		expect(subtitle).toMatch(/\{#if collapsed\}\s*<span class="subtext"/);
		const parts = sub.slice(sub.indexOf('const subLine'), sub.indexOf(".join(' · ')"));
		const at = ['machine,', 'branch,', 'showDir ?'].map((part) => parts.indexOf(part));
		expect(at).not.toContain(-1);
		expect(at).toEqual([...at].sort((a, b) => a - b));
	});

	it('names the machine once, as plain text before the branch on a wide header', () => {
		const wide = subtitle.slice(subtitle.indexOf('{:else}'));
		expect(wide.indexOf('class="machine"')).toBeGreaterThan(-1);
		expect(wide.indexOf('class="machine"')).toBeLessThan(wide.indexOf('class="branch"'));
		expect(subtitle).not.toContain('MachineBadge');
		expect(hostMarkup).toContain('showMachine={false}');
	});

	it('keeps the subtitle on one line', () => {
		const rule = sub.slice(sub.indexOf('.tsub {'), sub.indexOf('}', sub.indexOf('.tsub {')));
		expect(rule).toContain('white-space: nowrap');
		expect(rule).toContain('overflow: hidden');
		expect(rule).not.toContain('flex-wrap');
	});

	it('leaves the star and the tags to the ⋯ menu', () => {
		expect(hostMarkup).not.toContain('onTogglePin={');
		expect(hostMarkup).not.toContain('showLabels={');
		expect(hostMarkup).not.toContain('<HeaderLabels');
		expect(subtitle).not.toContain('<HeaderLabels');
		expect(subtitle).not.toContain('icon="star"');
		expect(hostMarkup).toContain('onpin={onTogglePin ? () => onTogglePin?.(session) : undefined}');
		expect(hostMarkup).toContain('labels={showLabels ? labels : undefined}');
	});
});

describe('provider pill', () => {
	it('is the one trigger for the details, named and kept as the journey target', () => {
		expect(pill).toContain('label={m.drawer_meta_details()}');
		expect(pill).toContain('data-journey="head-details"');
		expect(pill).toContain('bind:open={detailsOpen}');
		for (const msgs of [en, fr]) expect(JSON.parse(msgs).drawer_meta_details).toBeTruthy();
	});

	it('feeds the pill logo, model, effort and context, not the cost', () => {
		for (const p of [
			'adapter={session.adapter_id}',
			'model={session.model}',
			'effort={session.effort}',
			'context={pillContext}',
			'{brief}'
		])
			expect(pill, p).toContain(p);
		expect(pill).not.toContain('cost={');
		expect(script).toContain('const cost = $derived(headerCost(totals.cost, totals.total, lf.data));');
	});

	it('goes brief whenever the header collapses', () => {
		expect(host).toMatch(/<HeaderMeta [^>]*brief=\{collapsed\}/);
	});

	it('replaces the separate model chip, logo, meter, token sum and cost text', () => {
		for (const s of ['<TokenUsage', 'class="meta-trail"', 'class="hmeta"', 'sessions_langfuse_calls_short'])
			expect(header, s).not.toContain(s);
		expect(markup.split('<AdapterIcon')).toHaveLength(2);
		expect(pill).toContain('<AdapterIcon');
		expect(markup.indexOf('<ContextMeter')).toBeGreaterThan(markup.indexOf('<ProviderPill'));
	});

	it('holds the full readout: model editor, context, tokens, cost, calls', () => {
		expect(pill).toContain('{@render modelMeta()}');
		expect(pill).toContain('<ContextMeter {session} {archived} />');
		for (const k of ['in', 'out', 'cache_read', 'cache_write', 'total', 'cost'])
			expect(pill, k).toContain(`m.drawer_details_${k}()`);
		expect(pill).toContain('{@render costText()}');
		expect(pill).toContain('{#if calls > 0}');
		const start = markup.indexOf('{#snippet modelMeta');
		const snippet = markup.slice(start, markup.indexOf('{/snippet}', start));
		expect(snippet).toContain('<ModelPicker');
		expect(snippet).toContain('onclick={applyModelChange}');
		expect(snippet).toContain('onclick={() => (modelEditing = false)}');
		expect(snippet).toContain('onclick={openModelEditor}');
		expect(snippet).toContain('<Icon name="edit" size={12} />');
		expect(snippet).toContain('<Icon name="fork" size={12} />');
	});

	it('brands the Model row with the provider logo and the account mark', () => {
		const row = pill.slice(pill.indexOf('class="mp-row mp-model"'), pill.indexOf('</div>', pill.indexOf('class="mp-row mp-model"')));
		expect(row).toContain('<AdapterIcon adapter={session.adapter_id} size={14} />');
		expect(row).toContain('<AccountBadge name={session.account_name} />');
		expect(row.indexOf('<AdapterIcon')).toBeLessThan(row.indexOf('{@render modelMeta()}'));
		expect(row).toContain('<RebindTrail sessionId={session.id} />');
		expect(host).not.toContain('RebindTrail');
	});

	it('separates the readout sections with the kit Divider', () => {
		expect(pill).not.toContain('mp-sep');
		expect(pill.match(/<Divider decorative spacing="0" \/>/g) ?? []).toHaveLength(3);
	});

	it('sources the cost once: Langfuse, harness, else the plan', () => {
		const snippet = markup.slice(markup.indexOf('{#snippet costText()}'), markup.indexOf('{/snippet}', markup.indexOf('{#snippet costText()}')));
		expect(snippet).toContain('m.drawer_cost_plan()');
		expect(snippet).toContain('m.drawer_cost_source_langfuse()');
		expect(snippet).toContain('m.drawer_cost_source_harness()');
		expect(script).toContain('() => langfuseAvailable');
	});

	it('sets the model in mono and figures in tabular sans', () => {
		const snippet = markup.slice(markup.indexOf('{#snippet modelMeta'), markup.indexOf('{/snippet}', markup.indexOf('{#snippet modelMeta')));
		expect(snippet.match(/<Badge[^>]*\bmono\b/g) ?? []).toHaveLength(3);
		expect(pill).toContain('<Text numeric size="xs" tone="muted">{row.v}</Text>');
	});

	it('shows the context percent, or the token count when the window is unknown', () => {
		expect(script).toMatch(/text: meter\.fill === null \? meter\.label : `\$\{Math\.round\(meter\.fill \* 100\)\}%`/);
	});

	it('draws the context bar with the kit Progress, never thinner than a sliver', () => {
		expect(meter).toContain('<Progress');
		expect(meter).toContain('value={shown}');
		expect(meter).toMatch(/const shown = \$derived\(meter\?\.fill == null \? 0 : Math\.max\(MIN_FILL, meter\.fill \* 100\)\)/);
		expect(meter).toContain('const MIN_FILL = 8;');
		expect(meter).toContain("markers={meter.mark === null ? [] : [{ at: meter.mark * 100, tone: 'warn' }]}");
	});

	it('opens the auto follow-up settings inline from the context row', () => {
		expect(meter).not.toContain('<Popover');
		expect(meter).toContain('aria-expanded={open}');
		expect(meter).toContain('data-testid="context-meter-menu"');
		expect(meter).toContain('m.provider_pill_context()');
		for (const msgs of [en, fr]) expect(JSON.parse(msgs).provider_pill_context).toBeTruthy();
	});

	it('adds no horizontal overflow escape hatch', () => {
		expect(header).not.toContain(':global(');
		expect(header).not.toContain('overflow-x');
		expect(css).not.toContain('@media');
	});
});
