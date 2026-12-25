import {
	drafts,
	readSpawnSlot,
	type SpawnSlotPayload,
	LAST_SPAWN_NAME,
	LAST_SPAWN_LABELS,
	nextSessionName
} from '#lib/drafts.ts';
import { FOLLOWUP_RELATION } from '#lib/followup.ts';
import { kitOfForm, type SpecForm } from './profiles';
import { requestPrefill } from './requestKit';
import type { EnvRow, Form, SpawnPrefill } from './types';

export const blank: Form = {
	machine_id: '',
	adapter_id: 'claude-code',
	working_dir: '',
	name: '',
	prompt: '',
	permission_mode: '' as Form['permission_mode'],
	dispatcher: '',
	dispatch_adapter: 'claude-code',
	identity: '',
	repo: '',
	ticket: '',
	prompt_file: '',
	model_claude: '',
	model_codex: '',
	model_account: '',
	account: '',
	account_provider: '',
	effort_claude: '',
	effort_codex: '',
	service_tier: '',
	timeout: '',
	context_pack_url: '',
	context_pack_ref: '',
	context_pack_subdir: '',
	context_pack_token: '',
	labels: [],
	context_items: [],
	context_auto: false,
	auto_archive: false
};

/** The kit the form opens with instead of the machine's last-used profile. */
export interface GivenKit {
	kit: SpecForm;
	profileId: string | null;
	/** It overrules the profile it names; else that profile's current kit does. */
	own: boolean;
}

export interface Seed {
	form: Form;
	given: GivenKit | null;
	followupParent: string | null;
	/** Null when neither the prefill nor the slot says. */
	archiveSource: boolean | null;
	draftId: string | null;
	/** The slot is this draft's own. */
	slotOfDraft: boolean;
	draftFilesLoaded: boolean;
	/** A restored slot or an "Edit draft" prefill: memory recall must not overwrite it. */
	loadedDraft: boolean;
	/** Values never come back from disk: only the keys are re-proposed, a
	 * draft's as stored on the server. */
	envRows: EnvRow[];
}

function stripPrefill(prefill: SpawnPrefill | null) {
	const {
		draft_id,
		env_keys,
		label_ids,
		auto_archive,
		context_names,
		context_auto,
		profile_id,
		relation,
		parent_session_id,
		archive_source,
		followup_file: _f,
		...form
	} = prefill ?? {};
	const followupParent = relation === FOLLOWUP_RELATION ? (parent_session_id ?? null) : null;
	return {
		draft_id,
		env_keys,
		label_ids,
		auto_archive,
		context_names,
		context_auto,
		profile_id,
		followupParent,
		archiveSource: archive_source === undefined ? null : archive_source === '1',
		form
	};
}

/** What an unfinished form of this slot was about to launch. Its context picks
 *  stay behind: they follow the filters of this open. */
function resumePrefill(saved: SpawnSlotPayload): SpawnPrefill | null {
	if (!saved.request || !saved.prompt?.trim()) return null;
	const harness = saved.request.adapter_id ?? 'claude-code';
	const { context_names: _n, context_auto: _a, ...kit } = requestPrefill({ ...saved.request }, harness);
	return kit as SpawnPrefill;
}

/** A draft, a follow-up or an unfinished form brings its own kit; any other
 *  prefill launches with the machine's profile. */
function kitGiven(prefill: SpawnPrefill | null, resumed: boolean): boolean {
	if (resumed) return true;
	return !!prefill?.adapter_id && (!!prefill.draft_id || prefill.relation === FOLLOWUP_RELATION);
}

/** Seed the form from its local slot and the prefill. Non-empty prefill
 * values win over the slot; empty ones never clear what the slot holds. */
export function seedForm(prefill: SpawnPrefill | null, slotKey: string): Seed {
	try {
		const saved: SpawnSlotPayload = readSpawnSlot(slotKey) ?? {};
		const raw = Object.keys(saved).length > 0;
		const resumed = prefill ? null : resumePrefill(saved);
		const stripped = stripPrefill(prefill ?? resumed);
		const { draft_id, env_keys, label_ids, auto_archive, form: prefillForm } = stripped;
		const keys = new Map<string, boolean>();
		for (const r of saved.envRows ?? []) {
			if (r?.key) keys.set(String(r.key), (r as { stored?: unknown }).stored === true);
		}
		for (const k of env_keys?.split(',') ?? []) if (k) keys.set(k, true);
		// Context picks follow the filters of this open, never an old draft's.
		const {
			envRows: _envRows,
			draftId: _draftId,
			attachmentNames: _names,
			draftFilesLoaded,
			context_items: _items,
			context_auto: _auto,
			request: _request,
			ownKit,
			...savedForm
		} = saved;
		const filled = Object.fromEntries(
			Object.entries(prefillForm).filter(([, v]) => v !== '' && v != null)
		);
		const hasKit = kitGiven(prefill, !!resumed);
		// A given kit is whole: what it leaves open is a default, not the slot's.
		const slotKit = hasKit ? kitOfForm(blank) : {};
		const form = { ...blank, ...savedForm, ...slotKit, ...filled } as Form;
		if (hasKit && !form.model_account) {
			form.model_account = form.adapter_id === 'codex' ? form.model_codex : form.model_claude;
		}
		if (stripped.context_names) form.context_items = stripped.context_names.split(',');
		form.context_auto = stripped.context_auto === '1';
		if (label_ids !== undefined) form.labels = label_ids.split(',').filter(Boolean);
		form.auto_archive = auto_archive === undefined ? form.auto_archive === true : auto_archive === '1';
		// Fresh open: propose the last submitted name with a bumped suffix and
		// the last-used label set.
		if (!raw && !prefill) {
			const lastName = drafts.get(LAST_SPAWN_NAME);
			if (lastName) form.name = nextSessionName(lastName);
			if (!savedForm.labels) {
				form.labels = (drafts.get(LAST_SPAWN_LABELS) ?? '').split(',').filter(Boolean);
			}
		}
		const draftId = draft_id ?? saved.draftId ?? null;
		const slotOfDraft = !!draftId && saved.draftId === draftId;
		return {
			form,
			given: hasKit
				? {
						kit: kitOfForm(form),
						profileId: stripped.profile_id ?? null,
						own: !!prefill || ownKit === true
					}
				: null,
			followupParent: stripped.followupParent,
			archiveSource: stripped.archiveSource,
			draftId,
			slotOfDraft,
			draftFilesLoaded: slotOfDraft && draftFilesLoaded === true,
			loadedDraft: (raw || !!draft_id) && !(prefill && !draft_id),
			envRows: [...keys].map(([key, stored]) => (stored ? { key, value: '', stored } : { key, value: '' }))
		};
	} catch {
		return {
			form: { ...blank, ...stripPrefill(prefill).form } as Form,
			given: null,
			followupParent: stripPrefill(prefill).followupParent,
			archiveSource: stripPrefill(prefill).archiveSource,
			draftId: null,
			slotOfDraft: false,
			draftFilesLoaded: false,
			loadedDraft: false,
			envRows: []
		};
	}
}
