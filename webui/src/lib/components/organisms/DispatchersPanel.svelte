<script lang="ts">
	import { errMessage } from '#lib/api.ts';
	import {
		useUserDispatchers,
		useDispatcherActions,
		useAccounts,
		useAccountPools,
		useMe,
		primaryProvider,
		type UserDispatcher,
	} from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { copyText } from '#lib/clipboard.ts';
	import { Badge, Button, Callout, Checkbox, ConfirmModal, DataTable, Field, Heading, Input, Modal, Select, Text } from '@dorsk/tsumikit';
	import { STACK_BELOW, dispatcherColumns, enrolledLifetime, formatExpiry, keyExpiry, relativeLabel, livenessLabel, livenessTone, permanentChoice, type Refusal } from '#lib/dispatchers.logic.ts';
	import InlineCode, { SLOT } from '#lib/components/atoms/InlineCode.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { getLocale } from '#lib/paraglide/runtime.js';
	import { now as clockNow } from '#lib/clock.svelte.ts';

	type Ask = { title: string; message?: string; label: string; run: () => void };
	let ask = $state<Ask | null>(null);
	let asking = $state(false);
	function confirmFirst(a: Ask) {
		ask = a;
		asking = true;
	}

	// Embedded under a page that already shows an <h1>, the panel's own heading
	// drops a level; standalone it stays an <h1>.
	let { heading = true }: { heading?: boolean } = $props();
	const uid = $props.id();

	const dispatchers = useUserDispatchers();
	const actions = useDispatcherActions();
	const me = useMe();
	const lifetime = $derived(permanentChoice(me.data));
	const refusalText: Record<Refusal, () => string> = {
		not_sign_in: m.dispatch_permanent_needs_sign_in,
		missing_scopes: m.dispatch_permanent_needs_scopes,
		missing_enroll: m.dispatch_permanent_needs_enroll,
		both: m.dispatch_permanent_needs_both
	};

	// Enroll editor state. `editing` holds the id when renaming, null when
	// enrolling fresh, undefined when the editor is closed. Declared before
	// `useAccounts` below: its `enabled` getter reads `editing` synchronously
	// at query creation, so the binding must already be initialized (a
	// later `let` would hit a temporal-dead-zone ReferenceError).
	let editing = $state<string | null | undefined>(undefined);

	// The default binding a dispatch that names no account routes through:
	// one account, or a pool whose members are elected per dispatch.
	const accounts = useAccounts(() => editing !== undefined);
	const pools = useAccountPools(() => editing !== undefined);
	const guard = (p: Promise<unknown>) => p.catch((e: Error) => toasts.error(e.message));

	let name = $state('');
	let kind = $state<'kubernetes' | 'docker' | 'http'>('kubernetes');
	// The bound default, as `"acct\0<name>\0<provider>"` or `"pool\0<name>"`,
	// or '' for none. The NUL separator can't appear in a name, so the split is
	// safe. One control, because the two bindings are mutually exclusive.
	let binding = $state('');
	let permanent = $state(false);
	const permanentShown = $derived(permanent && lifetime.available);

	const expiryText = (at: string) => formatExpiry(at, getLocale());
	const outcome = $derived(enrolledLifetime(me.data, permanent));

	const bindingOf = (d: UserDispatcher) =>
		d.default_account
			? `acct\0${d.default_account}\0`
			: d.default_pool
				? `pool\0${d.default_pool}`
				: '';

	/** Split the picked binding into the two fields the API takes, where '' unbinds. */
	function bindingFields(picked: string): { default_account: string; default_pool: string } {
		const [kind, name] = picked ? picked.split('\0') : [];
		return {
			default_account: kind === 'acct' ? (name ?? '') : '',
			default_pool: kind === 'pool' ? (name ?? '') : '',
		};
	}

	// One-shot key reveal after enroll — the server never echoes it again.
	let newKey = $state<string | null>(null);
	let newKeyExpiresAt = $state<string | null>(null);

	function resetForm() {
		name = '';
		kind = 'kubernetes';
		binding = '';
	}

	function openEnroll() {
		resetForm();
		permanent = lifetime.preselect;
		editing = null;
	}

	function openRename(d: UserDispatcher) {
		editing = d.id;
		name = d.name;
		kind = (d.kind as 'kubernetes' | 'docker' | 'http') ?? 'kubernetes';
		binding = bindingOf(d);
	}

	function close() {
		editing = undefined;
	}

	async function save() {
		if (!name.trim()) {
			toasts.error(m.dispatch_err_name_required());
			return;
		}
		try {
			if (editing) {
				await actions.rename(editing, { name: name.trim(), ...bindingFields(binding) });
				toasts.ok(m.dispatch_toast_renamed());
				close();
			} else {
				const [kindTag, first, provider] = binding ? binding.split('\0') : [];
				const r = await actions.enroll({
					name: name.trim(),
					kind,
					...(kindTag === 'acct' ? { account: first, provider } : {}),
					...(kindTag === 'pool' ? { pool: first } : {}),
					permanent: permanentShown,
				});
				close();
				newKey = r.dispatcher_key;
				newKeyExpiresAt = r.expires_at;
			}
		} catch (e) {
			toasts.error(errMessage(e));
		}
	}

	function remove(d: UserDispatcher) {
		confirmFirst({
			title: m.dispatch_confirm_remove({ name: d.name }),
			label: m.common_remove(),
			run: () => guard(actions.remove(d.id).then(() => toasts.ok(m.dispatch_toast_removed())))
		});
	}

	async function copyKey() {
		if (!newKey) return;
		await copyText(newKey, m.dispatch_toast_key_copied());
	}

	const rows = $derived([...(dispatchers.data ?? [])]);

	const cols = dispatcherColumns();

	const expiringHint = $derived(m.dispatch_key_expiring_hint({ flag: SLOT }).split(SLOT));
</script>

{#snippet colName(d: UserDispatcher)}
	<Text weight="semibold" title={d.name}>{d.name}</Text>
{/snippet}
{#snippet colActions(d: UserDispatcher)}
	<Button size="sm" variant="ghost" onclick={() => openRename(d)}>{m.dispatch_rename()}</Button>
	<Button size="sm" variant="ghost" tone="danger" onclick={() => remove(d)}>{m.common_remove()}</Button>
{/snippet}
{#snippet colKind(d: UserDispatcher)}
	<span class="cell"><Badge>{d.kind}</Badge></span>
{/snippet}
{#snippet colStatus(d: UserDispatcher)}
	{@const expired = keyExpiry(d.key_expires_at, clockNow(30_000)).state === 'expired'}
	<span class="cell"><Badge tone={livenessTone(d, expired)}>{livenessLabel(d, expired)}</Badge></span>
{/snippet}
{#snippet colKey(d: UserDispatcher)}
	<span class="key">{d.key_preview ?? '—'}</span>
{/snippet}
{#snippet colExpires(d: UserDispatcher)}
	{@const expiry = keyExpiry(d.key_expires_at, clockNow(30_000))}
	<span class="cell">
		{#if expiry.state === 'never'}
			<Text tone="faint">{m.dispatch_key_never()}</Text>
		{:else if expiry.state === 'unknown'}
			<Text tone="faint">{m.dispatch_key_unknown()}</Text>
		{:else if expiry.state === 'expired'}
			<Badge tone="danger">{m.dispatch_key_expired()}</Badge>
		{:else}
			<Badge tone="warn">{@render ago(expiry.at)}</Badge>
		{/if}
	</span>
{/snippet}
{#snippet ago(at: string, pastOnly = false)}
	<time datetime={at} title={expiryText(at)}>{relativeLabel(at, clockNow(30_000), getLocale(), { pastOnly })}</time>
{/snippet}
{#snippet colSeen(d: UserDispatcher)}
	<span class="cell"><Text tone="faint">{@render ago(d.last_seen_at, true)}</Text></span>
{/snippet}

{#if heading}<div class="bar"><Heading level={1}>{m.dispatch_heading()}</Heading></div>{/if}

<div class="intro">
	<div class="intro-text">
		<Text as="p" tone="muted" size="sm">
			<InlineCode text={m.dispatch_intro({ command: SLOT })} code="/dispatch" />
		</Text>
	</div>
	<Button control variant="primary" onclick={openEnroll}>{m.dispatch_enroll_button()}</Button>
</div>

<div class="table">
<DataTable
	columns={cols}
	rows={rows}
	rowKey={(d) => d.id}
	layout="fixed"
	responsive="stack"
	stackBelow={STACK_BELOW}
	loading={dispatchers.isLoading}
	loadingLabel={m.common_loading()}
	empty={m.dispatch_empty()}
	rowActions={colActions}
	rowActionsLabel={m.dispatch_col_actions()}
	cellSnippets={{ name: colName, kind: colKind, status: colStatus, key: colKey, expires: colExpires, seen: colSeen }}
/>
</div>

{#if editing !== undefined}
	<Modal title={editing ? m.dispatch_modal_rename_title() : m.dispatch_modal_enroll_title()} onclose={close}>
		{#snippet body()}
			<div class="editor-body">
				<Field label={m.dispatch_field_name()}>
					<Input bind:value={name} placeholder="my-worker" />
				</Field>
				{#if !editing}
					<Field label={m.dispatch_field_type()}>
						<Select bind:value={kind}>
							<option value="kubernetes">kubernetes</option>
							<option value="docker">docker</option>
							<option value="http">http</option>
						</Select>
					</Field>
					<Text as="p" tone="muted" size="sm">
						{m.dispatch_enroll_hint()}
					</Text>
					<div class="lifetime">
						<Checkbox
							checked={permanentShown}
							onchange={(e) => (permanent = e.currentTarget.checked)}
							disabled={!lifetime.available}
							label={m.dispatch_permanent_label()}
							aria-describedby="{uid}-lifetime"
						/>
						<div id="{uid}-lifetime" class="lifetime-hints">
							{#if outcome}
								<Text as="p" tone="muted" size="sm">
									{#if outcome.kind === 'permanent'}
										{m.dispatch_lifetime_permanent()}
									{:else if outcome.kind === 'never'}
										{m.dispatch_lifetime_never()}
									{:else}
										{m.dispatch_lifetime_expires({ at: expiryText(outcome.at) })}
									{/if}
								</Text>
							{/if}
							{#if lifetime.refusal}
								<Text as="p" tone="muted" size="sm">{refusalText[lifetime.refusal]()}</Text>
							{/if}
						</div>
					</div>
				{/if}
				<Field label={m.dispatch_field_default_binding()}>
					<Select bind:value={binding}>
						<option value="">{m.dispatch_account_none_option()}</option>
						<optgroup label={m.dispatch_binding_group_pools()}>
							{#each pools.data ?? [] as p (p.id)}
								<option value={`pool\0${p.name}`}>{p.name}</option>
							{/each}
						</optgroup>
						<optgroup label={m.dispatch_binding_group_accounts()}>
							{#each accounts.data ?? [] as a (a.id)}
								<option value={`acct\0${a.name}\0${primaryProvider(a)?.provider ?? ''}`}>{a.name} ({primaryProvider(a)?.provider ?? m.spawn_no_provider()})</option>
							{/each}
						</optgroup>
					</Select>
					<Text as="p" tone="muted" size="sm">{m.dispatch_binding_hint()}</Text>
				</Field>
			</div>
		{/snippet}
		{#snippet footer()}
			<div class="spacer"></div>
			<Button onclick={close}>{m.common_cancel()}</Button>
			<Button variant="primary" onclick={save}>{editing ? m.common_save() : m.dispatch_enroll_action()}</Button>
		{/snippet}
	</Modal>
{/if}

{#if newKey}
	<Modal title={m.dispatch_modal_enrolled_title()} onclose={() => (newKey = null)}>
		{#snippet body()}
			<div class="editor-body">
				<Text as="p" tone="muted" size="sm">
					{m.dispatch_key_reveal_hint()}
				</Text>
				<div class="keybox"><code>{newKey}</code></div>
				{#if newKeyExpiresAt}
					<Callout tone="warn" title={m.dispatch_key_expiring_title({ at: expiryText(newKeyExpiresAt) })}>
						{expiringHint[0]}<Text variant="code" nowrap>--permanent</Text>{expiringHint[1]}
					</Callout>
				{/if}
			</div>
		{/snippet}
		{#snippet footer()}
			<div class="spacer"></div>
			<Button onclick={copyKey}>{m.common_copy()}</Button>
			<Button variant="primary" onclick={() => (newKey = null)}>{m.common_close()}</Button>
		{/snippet}
	</Modal>
{/if}

{#if ask}
	<ConfirmModal
		bind:open={asking}
		tone="danger"
		title={ask.title}
		message={ask.message}
		confirmLabel={ask.label}
		cancelLabel={m.common_cancel()}
		onconfirm={ask.run}
	/>
{/if}

<style>
	.bar {
		margin-bottom: var(--sp-2);
	}
	.intro {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-start;
		gap: var(--sp-3) var(--sp-4);
		margin-bottom: var(--sp-4);
	}
	.intro-text {
		flex: 1 1 20rem;
		min-width: 0;
	}
	.cell {
		font-family: var(--font-sans);
	}
	.table :global(td.dt-actions) {
		opacity: 1;
	}
	/* French sets a narrow no-break space before a colon; the kit writes the
	   card's "Key:" label itself. */
	.table :global([data-stacked] tr td[data-role='detail']:lang(fr)::before) {
		content: attr(data-label) '\202F: ';
	}
	/* The kit gives a card title at least 12rem and lets it push the actions to
	   their own line; here the name truncates so Rename and Remove keep its row. */
	.table :global([data-stacked] tr td[data-role='title']) {
		flex-basis: 0;
		min-width: 0;
	}
	.key {
		font-family: var(--font-mono);
		font-size: var(--fs-sm);
		color: var(--text-faint);
	}
	.lifetime-hints {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
	}
	.lifetime {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
	}
	.editor-body {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
	.keybox {
		padding: var(--sp-2) var(--sp-3);
		background: var(--surface-2, var(--surface));
		border: 1px solid var(--border);
		border-radius: var(--radius-sm, 4px);
		overflow-x: auto;
	}
	.keybox code {
		font-size: var(--fs-sm);
		word-break: break-all;
	}
</style>
