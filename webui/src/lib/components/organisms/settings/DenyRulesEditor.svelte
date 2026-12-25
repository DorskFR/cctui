<script lang="ts">
	import { Button, Icon, Input, Switch, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import {
		SUGGESTIONS,
		SUGGESTION_IDS,
		addRule,
		isDenyRule,
		ownRules,
		removeRule,
		setRule,
		setSuggestion,
		suggestionOn,
		type SuggestionId
	} from '#lib/denyRules.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	const LABEL: Record<SuggestionId, () => string> = {
		aws: m.deny_rules_aws,
		ssh: m.deny_rules_ssh,
		force_push: m.deny_rules_force_push
	};
	const HELP: Record<SuggestionId, () => string> = {
		aws: () => SUGGESTIONS.aws[0],
		ssh: () => SUGGESTIONS.ssh[0],
		force_push: m.deny_rules_force_push_help
	};

	const rules = $derived(settings.denyRules);
	let draft = $state('');
	const typed = $derived(draft.trim());
	const wrong = $derived(!!typed && !isDenyRule(typed));

	function add() {
		if (!typed || wrong) return;
		settings.setDenyRules(addRule(rules, typed));
		draft = '';
	}
</script>

<Text as="p" tone="muted" size="sm" measure="60ch">{m.deny_rules_intro()}</Text>
<SettingGroup>
	{#each SUGGESTION_IDS as id (id)}
		<SettingRow label={LABEL[id]()} help={HELP[id]()} inline>
			<Switch
				size="sm"
				label={LABEL[id]()}
				bind:checked={
					() => suggestionOn(rules, id),
					(on: boolean) => settings.setDenyRules(setSuggestion(rules, id, on))
				}
			/>
		</SettingRow>
	{/each}
	{#each ownRules(rules) as r (r.rule)}
		<div class="own" data-setting-row data-deny-rule={r.rule}>
			<span class="rule"><Text as="span" size="sm" mono>{r.rule}</Text></span>
			<Button
				size="sm"
				variant="ghost"
				hoverDanger
				aria-label={m.deny_rules_remove({ rule: r.rule })}
				title={m.common_delete()}
				onclick={() => settings.setDenyRules(removeRule(rules, r.rule))}
			>
				<Icon name="x" size={12} />
			</Button>
			<Switch
				size="sm"
				label={r.rule}
				bind:checked={() => r.on, (on: boolean) => settings.setDenyRules(setRule(rules, r.rule, on))}
			/>
		</div>
	{/each}
	<div class="own" data-setting-row>
		<Input
			grow
			mono
			bind:value={draft}
			maxlength={500}
			placeholder="Bash(npm publish *)"
			aria-label={m.deny_rules_add()}
			aria-invalid={wrong || undefined}
			onkeydown={(e: KeyboardEvent) => {
				if (e.key === 'Enter' && !e.isComposing) add();
			}}
		/>
		<Button
			size="sm"
			aria-label={m.deny_rules_add()}
			title={m.deny_rules_add()}
			disabled={!typed || wrong}
			onclick={add}
		>
			<Icon name="plus" size={12} />
		</Button>
	</div>
</SettingGroup>
{#if wrong}
	<Text as="div" size="xs" tone="danger" data-deny-wrong>{m.deny_rules_wrong()}</Text>
{/if}
{#if settings.saveError}
	<Text as="div" size="xs" tone="danger">{settings.saveError}</Text>
{/if}

<style>
	.own {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-4);
		border-top: 1px solid var(--border);
		min-width: 0;
	}
	.rule {
		flex: 1;
		min-width: 0;
		overflow-wrap: anywhere;
	}
</style>
