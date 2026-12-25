<script lang="ts">
	import { flushSync, tick, untrack } from 'svelte';
	import type { FollowupReason } from '@bindings/FollowupReason';
	import type { FollowupResponse } from '@bindings/FollowupResponse';
	import type { SendFollowup } from '@bindings/SendFollowup';
	import { insertBlock } from './insertText';
	import { splitDictated } from '#lib/voice/dictatedMark.ts';
	import { insertAtCaret, quoteMarkdown } from './format';
	import { errMessage } from '#lib/api.ts';
	import type { SessionListItem } from '@bindings/SessionListItem';
	import AttachmentList from '#lib/components/molecules/AttachmentList.svelte';
	import PromptField from '#lib/components/organisms/PromptField.svelte';
	import {
		endpoints,
		pendingScheduled,
		useScheduledActions,
		useMachineResources,
		useScheduledMessages,
		useSessionAttachments
	} from '#lib/queries/index.ts';
	import {
		Button,
		IconButton,
		InputGroup,
		Text,
		formatTimestamp,
		type MenuItem
	} from '@dorsk/tsumikit';
	import ArchivedActions from './ArchivedActions.svelte';
	import ScheduleCustomModal from './ScheduleCustomModal.svelte';
	import ScheduledMessages from './ScheduledMessages.svelte';
	import RedactedChips from './RedactedChips.svelte';
	import SpeechCapsHint from './SpeechCapsHint.svelte';
	import { wrapRedacted } from '#lib/redactTag.ts';
	import { toggleQuote } from '#lib/quoteToggle.ts';
	import SendButton from './SendButton.svelte';
	import VoiceControls from './VoiceControls.svelte';
	import ComposerVoiceOverlay from './ComposerVoiceOverlay.svelte';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import { liveSession } from '#lib/voice/liveSession.svelte.ts';
	import { pushToTalk } from '#lib/voice/pushToTalk.ts';
	import { CacheColdClock } from './cacheCold.svelte';
	import { followupDue } from './contextMeter';
	import { removeFileToken } from '#lib/attachments.ts';
	import { PromptAttachments } from '#lib/promptAttachments.svelte.ts';
	import { filePickGuard } from '#lib/filePickGuard.ts';
	import { scheduleBody } from './scheduleBody';
	import { coldSendItems, scheduleMenuItems } from './scheduleMenu';
	import { parseCustom, toLocalInput } from './scheduleTimes';
	import { drafts, composerKey, DRAFT_ADDED, history as msgHistory } from '#lib/drafts.ts';
	import { serverDrafts } from '#lib/serverDrafts.ts';
	import { HistoryNav } from '#lib/historyNav.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import type { ScrollController } from './scroll.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { settings } from '#lib/settings.svelte.ts';
	import { followupStart, launchFollowup, coldRuleFor, routeEnter, showColdOffer } from '#lib/followup.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { composerClearance } from '#lib/composerClearance.ts';
	import MachineOfflineNotice from './MachineOfflineNotice.svelte';
	import { offlineMachine } from './machineOffline';

	let {
		session,
		archived,
		lastAgentAt,
		supportsAttachments,
		scroll,
		onsend,
		stageFiles,
		onNewFromScript,
		onFork,
		onResume,
		onFollowup,
		onfollowupstarted,
		voiceEnabled = false,
		live,
		onvoicelive,
		carriesDraft = () => false
	}: {
		session: SessionListItem;
		archived: boolean;
		/** Newest agent event this pane saw stream in, in ms. */
		lastAgentAt: number | null;
		supportsAttachments: boolean;
		scroll: ScrollController;
		// Send a final message body (text + any appended staged-attachment paths).
		onsend: (body: string, dictated?: boolean, followup?: SendFollowup) => void;
		// Upload staged attachments, returning their absolute paths.
		stageFiles: (files: File[]) => Promise<{ paths: string[] }>;
		onNewFromScript: () => void;
		onFork?: () => void;
		onResume?: () => void;
		onFollowup?: (instruction?: string, files?: File[]) => void;
		/** The server took a follow-up of this session. */
		onfollowupstarted?: (res: FollowupResponse, instruction: string, reason: FollowupReason) => void;
		/** The instance transcribes speech: show dictation. */
		voiceEnabled?: boolean;
		live?: LiveVoice;
		/** Voice mode is available: toggles it. */
		onvoicelive?: (keep?: boolean) => void;
		/** Moving from one session to the other keeps the typed draft, unless
		 *  the other already has one. */
		carriesDraft?: (from: string, to: string) => boolean;
	} = $props();

	let focused = $state(false);
	const voiceLive = $derived(live?.active === true);
	const callMuted = $derived(live?.muted || live?.asleep);
	$effect(() => {
		if (archived && voiceLive) onvoicelive?.();
	});

	// Changes only with the session: the list hands over a new object on every refresh.
	const sid = $derived(session.id);
	// svelte-ignore state_referenced_locally
	let draftId = session.id;
	let input = $state(drafts.get(composerKey(draftId)));
	let revealed = $state<ReadonlySet<string>>(new Set());
	$effect(() => {
		const id = sid;
		if (id !== draftId) {
			const from = draftId;
			draftId = id;
			const own = drafts.get(composerKey(id));
			if (!own && untrack(() => carriesDraft(from, id))) drafts.clear(composerKey(from));
			else input = own;
		}
		// Writing what is there already would undo what the server has added since.
		if (input !== drafts.get(composerKey(id))) drafts.set(composerKey(id), input);
	});
	$effect(() => {
		const key = composerKey(sid);
		const added = (e: Event) => {
			if ((e as CustomEvent).detail === key) input = drafts.get(key);
		};
		window.addEventListener(DRAFT_ADDED, added);
		return () => window.removeEventListener(DRAFT_ADDED, added);
	});
	let dictatedDraft = $state(false);
	$effect(() => {
		if (!input.trim()) dictatedDraft = false;
	});

	// A draft written on another device lands after first paint (which seeds from
	// the local mirror), so adopt it only while the box still holds what we seeded.
	$effect(() => {
		const key = composerKey(sid);
		const seeded = untrack(() => input);
		void serverDrafts.ready.then(() => {
			const roamed = drafts.get(key);
			if (roamed && untrack(() => input) === seeded) input = roamed;
			void serverDrafts.refresh(key);
		});
	});

	const stagedQuery = useSessionAttachments(
		() => session.id,
		() => supportsAttachments && !archived
	);
	const att = new PromptAttachments({
		draftKey: () => composerKey(sid),
		enabled: () => supportsAttachments && !archived,
		input: () => input,
		setInput: (text) => (input = text),
		stagedNames: () => (stagedQuery.data ?? []).map((a) => a.name),
		el: () => scroll.textarea
	});
	const spoken = $derived(supportsAttachments && !archived && liveSession.reaches(sid));
	const field = {
		upload: (files: File[]) => stageFiles(files),
		failed: (e: unknown) => toasts.error(m.voice_attach_failed({ message: errMessage(e) }))
	};
	$effect(() => {
		if (!spoken || att.restoring) return;
		void liveSession.calls;
		// Sent as typed, they are not to go with what is said meanwhile.
		const files = att.error || att.uploading ? [] : [...att.files];
		const pending = att.images.pending.length > 0;
		untrack(() => liveSession.files.show(sid, files, pending, field));
	});
	$effect(() => {
		const id = sid;
		const end = liveSession.files.onGone((gone, files) => {
			if (gone !== id) return false;
			att.drop(files);
			return true;
		});
		return () => {
			end();
			liveSession.files.left(id);
		};
	});
	let filePicker = $state<HTMLInputElement>();
	const pickGuard = filePickGuard(() => toasts.error(m.attach_pick_lost()));
	export function addFiles(incoming: File[]) {
		att.add(incoming);
	}
	export function setDragActive(active: boolean) {
		att.setDragActive(active);
	}

	const cache = new CacheColdClock({
		adapterId: () => session.adapter_id,
		model: () => session.model ?? null,
		lastActivityAt: () => session.last_activity_at ?? null,
		lastAgentAt: () => lastAgentAt
	});
	const coldRule = $derived(coldRuleFor(settings.followupWhenCold, cache.ttlMs));
	const burstTokens = $derived(session.estimated_burst_tokens ?? null);

	// ── Scheduled send ───────────────────────────────────────────
	const schedulingOn = $derived(hasFeature('scheduling'));
	const scheduled = useScheduledMessages(() => session.id);
	const scheduledActions = useScheduledActions(() => session.id);
	const scheduledCount = $derived(pendingScheduled(scheduled.data).length);
	let scheduledEl = $state<HTMLElement>();
	let customOpen = $state(false);
	let customValue = $state('');
	const canSchedule = $derived(
		(!!input.trim() || att.files.length > 0) && !att.uploading && att.images.pending.length === 0
	);
	let launching = $state(false);
	// What Send / Enter does right now. A cold Send starts a follow-up only
	// where this pane can open one.
	const route = $derived(
		onFollowup ? routeEnter(coldRule, cache.cold) : 'send'
	);
	const machines = useMachineResources(() => route === 'launch' && !archived);
	const offline = $derived(route === 'launch' ? offlineMachine(session, machines.data) : null);
	const coldItems = $derived(
		route === 'send'
			? null
			: { burstTokens, canSend: canSchedule && !launching, onsendhere: sendHere, onoptions: followup }
	);
	// A cold route already follows up; this labels the server's context rule on a plain send.
	const autoFollowupTokens = $derived(
		route === 'send' && !archived && followupDue(session) ? (session.context_tokens ?? null) : null
	);
	const autoItems = $derived<MenuItem[]>(
		autoFollowupTokens === null
			? []
			: [
					{
						id: 'send-here',
						label: m.autofollowup_send_here(),
						icon: 'send',
						disabled: !canSchedule,
						onselect: sendHere
					}
				]
	);
	const scheduleItems = $derived.by(() => {
		if (!schedulingOn) return coldItems ? coldSendItems(coldItems) : autoItems;
		const items = scheduleMenuItems({
			now: cache.now,
			canSchedule,
			scheduledCount,
			onpreset: (at) => void scheduleAt(at),
			oncustom: () => {
				customValue = toLocalInput(new Date(Date.now() + 3_600_000));
				customOpen = true;
			},
			onlist: () => scheduledEl?.scrollIntoView({ block: 'nearest', behavior: 'smooth' }),
			cold: coldItems
		});
		return [...autoItems, ...items];
	});

	async function scheduleAt(at: Date) {
		const text = input.trim();
		if (!schedulingOn || (!text && !att.files.length) || archived || att.uploading) return;
		if (att.error) {
			toasts.error(att.error);
			return;
		}
		const out = await scheduleBody(
			text,
			(t) => att.stage(t, stageFiles),
			(body) => scheduledActions.schedule(body, at)
		);
		if (!out.ok) {
			if (out.restore !== null) input = out.restore;
			if (out.error) toasts.error(m.composer_schedule_failed({ message: errMessage(out.error) }));
			return;
		}
		toasts.info(
			m.composer_schedule_toast({
				when: formatTimestamp(at, 'datetime')
			})
		);
		clearSent(text);
	}

	function scheduleCustom() {
		const at = parseCustom(customValue, new Date());
		if (!at) {
			toasts.error(m.composer_schedule_custom_invalid());
			return;
		}
		customOpen = false;
		void scheduleAt(at);
	}

	let coldOfferDismissed = $state<string | null>(null);
	const coldOffer = $derived(
		!!onFollowup &&
			showColdOffer(coldRule, cache.cold, coldOfferDismissed === session.id)
	);
	function followup() {
		if (followupStart(att.uploading || att.images.pending.length > 0) === 'blocked') {
			toasts.error(m.followup_attach_busy());
			return;
		}
		onFollowup?.(input.trim() || undefined, att.files.length ? [...att.files] : undefined);
	}
	function submit() {
		if (route === 'launch') void launch();
		else if (route === 'followup') followup();
		else void send();
	}

	function clearSent(text: string, id = session.id) {
		if (text) msgHistory.push(id, text);
		input = '';
		revealed = new Set();
		resetHistoryNav();
		drafts.clear(composerKey(id));
		void closeField();
	}

	/** Start the follow-up with the draft as its instruction. Staged files are
	 *  uploaded to this session first; the server carries the `Attached file`
	 *  block's uploads into the new one. The server archives this session once
	 *  the new one registers; until then the draft can come back through
	 *  `restoreDraft`. */
	async function launch() {
		const text = input.trim();
		if (launching || archived || (!text && att.files.length === 0)) return;
		if (followupStart(att.uploading || att.images.pending.length > 0) === 'blocked') {
			toasts.error(m.followup_attach_busy());
			return;
		}
		if (att.error) {
			toasts.error(att.error);
			return;
		}
		launching = true;
		const source = session.id;
		const machine = offline ?? session.machine_name ?? session.machine_id;
		const reason: FollowupReason = 'cold';
		try {
			const body = await att.stage(text, stageFiles);
			if (body === null) return;
			const out = await launchFollowup(source, body, reason, endpoints.followup);
			if (out.status === 'queued') {
				clearSent(body, source);
				toasts.info(m.composer_followup_queued_toast({ machine }));
				return;
			}
			if (out.status !== 'accepted') {
				if (body !== text) input = body;
				if (out.status === 'in_progress') toasts.info(m.followup_thread_in_progress());
				else
					toasts.error(
						m.spawn_toast_spawn_failed({
							error: out.error == null ? m.spawn_error_unknown() : errMessage(out.error)
						})
					);
				return;
			}
			clearSent(body, source);
			onfollowupstarted?.(out.followup, body, reason);
		} finally {
			launching = false;
		}
	}

	/** Put back an instruction whose follow-up failed, ahead of anything typed since. */
	export function restoreDraft(text: string) {
		const back = text.trim();
		if (!back || input.includes(back)) return;
		const typed = input.trim();
		input = typed ? `${text}\n\n${input}` : text;
		resetHistoryNav();
	}

	const nav = new HistoryNav({
		list: () => msgHistory.get(session.id),
		value: () => input,
		setValue: (v) => (input = v),
		el: () => scroll.textarea
	});
	function resetHistoryNav() {
		nav.reset();
	}
	$effect(() => {
		void session.id;
		nav.resetAll();
	});

	// Pull a still-pending message back into the composer to edit + resend.
	export function loadDraft(text: string) {
		const draft = splitDictated(text);
		input = draft.text;
		dictatedDraft = draft.dictated;
		resetHistoryNav();
		openField();
	}

	export function focus() {
		openField();
	}

	/** While a call runs, the field's box shows the call until it is opened to
	 *  type, and for as long as something is typed in it. */
	let writing = $state(false);
	/** More than the markers of attached files, which go with what is said. */
	const typed = $derived(
		att.files.reduce((text, f) => removeFileToken(text, f.name), input).trim() !== ''
	);
	const callLine = $derived(voiceLive && !writing && !typed);
	let fieldEl = $state<HTMLElement>();
	let trailEl = $state<HTMLElement>();
	let lineButton = $state<HTMLButtonElement>();
	$effect(() => {
		void sid;
		void voiceLive;
		writing = false;
	});

	/** Focus moves within the event: a phone opens its keyboard only then, and
	 *  a key that opened the field is typed into it. */
	function openField() {
		const covered = callLine;
		if (voiceLive) {
			writing = true;
			flushSync();
		}
		const el = scroll.textarea;
		el?.focus();
		if (covered) el?.setSelectionRange(el.value.length, el.value.length);
	}

	async function closeField() {
		if (!writing) return;
		const here = !!fieldEl?.contains(document.activeElement);
		writing = false;
		await tick();
		if (here && !coarsePointer) lineButton?.focus();
	}

	function onFieldBlur(e: FocusEvent) {
		// The line's own button goes away as the field opens.
		if (e.target === lineButton) return;
		// Another window took the focus; it comes back to the field.
		if (!document.hasFocus()) return;
		if (e.relatedTarget instanceof Node && trailEl?.contains(e.relatedTarget)) return;
		if (!typed) writing = false;
	}

	function pasteOnLine(e: ClipboardEvent) {
		if (supportsAttachments) att.onPaste(e);
		const text = e.clipboardData?.getData('text/plain');
		if (e.defaultPrevented || !text) return;
		e.preventDefault();
		openField();
		input += text;
		flushSync();
		scroll.textarea?.setSelectionRange(input.length, input.length);
	}

	/** Drop a block at the caret (a plugin pane's context), keeping the draft. */
	export async function insertText(text: string) {
		const el = scroll.textarea;
		const caret = el && document.activeElement === el ? el.selectionStart : undefined;
		const next = insertBlock(input, text, caret);
		input = next.value;
		resetHistoryNav();
		await tick();
		if (!el) return;
		el.focus();
		el.setSelectionRange(next.caret, next.caret);
	}

	/** A finished dictation: out the way Send would route it when its Send ended
	 *  it or the pref says so, so a cold session gets its follow-up; otherwise
	 *  into the draft. */
	async function dictated(text: string, send: boolean) {
		const out = send || settings.voice.autoSend;
		const attached = att.files.length > 0 || att.images.pending.length > 0;
		if (out && route === 'send' && !attached) return sendText(text, true);
		if (out && route === 'send' && (await sendDictatedFiles(text))) return;
		dictatedDraft = true;
		await insertText(text);
		if (out && route !== 'send') submit();
	}

	/** Sends what was dictated with what is attached; the typed draft stays.
	 *  False, and said why, when the files cannot go now. */
	async function sendDictatedFiles(text: string): Promise<boolean> {
		if (att.uploading || att.images.pending.length > 0) {
			toasts.error(m.dictated_attach_busy());
			return false;
		}
		if (att.error) {
			toasts.error(att.error);
			return false;
		}
		const files = [...att.files];
		const body = await att.stage(text, stageFiles);
		if (body === null) return false;
		att.drop(files);
		sendText(body, true);
		return true;
	}

	const dictation = new DictationSession(
		(text, send) => void dictated(text, send),
		() => voiceLive
	);
	$effect(() => () => dictation.cancel());
	const mediaButton = { session: dictation, blocked: () => voiceLive };
	$effect(() => {
		if (voiceEnabled && !archived && settings.voice.mediaButton) return pushToTalk.register(mediaButton);
	});
	let leadW = $state(0);
	let trailW = $state(0);

	/** Quote a message into the draft as a Markdown blockquote, keeping whatever
	 *  is already typed and leaving the caret under the quote. */
	export async function insertQuote(text: string) {
		const block = quoteMarkdown(text);
		if (!block) return;
		const el = scroll.textarea;
		const caret = el && document.activeElement === el ? el.selectionStart : undefined;
		const next = insertAtCaret(input, caret, block);
		input = next.text;
		resetHistoryNav();
		await tick();
		if (!el) return;
		el.focus();
		el.setSelectionRange(next.caret, next.caret);
		el.scrollIntoView({ block: 'nearest' });
	}

	/** A plugin pane's message: goes out through the same path as a typed one,
	 *  the draft stays. */
	export function sendText(text: string, dictated = false) {
		const body = text.trim();
		if (!body || archived) return;
		onsend(body, dictated);
		msgHistory.push(session.id, body);
	}

	/** Nothing typed, attached, dictated, scheduled or on its way out. */
	export function isIdle(): boolean {
		return (
			!archived &&
			!input &&
			att.files.length === 0 &&
			att.images.pending.length === 0 &&
			!att.uploading &&
			!launching &&
			!voiceLive &&
			!dictation.active &&
			scheduledCount === 0
		);
	}

	/** Send `text` as if it had been typed: `submit` decides whether it goes out
	 *  here or starts a follow-up. */
	export function quickReply(text: string) {
		if (!isIdle()) return;
		input = text;
		submit();
	}

	function sendHere() {
		void send('never');
	}

	async function send(followup: SendFollowup = 'auto') {
		const text = input.trim();
		// Attachments alone are a valid message (the staged paths become the body).
		if ((!text && att.files.length === 0) || archived || att.uploading || att.images.pending.length)
			return;
		if (att.error) {
			toasts.error(att.error);
			return;
		}
		const body = await att.stage(text, stageFiles);
		if (body !== null) sendBody(body, followup);
	}

	// Hand the final body off to the parent's send orchestration, then clear the
	// composer + record the sent message in history.
	function sendBody(text: string, followup: SendFollowup) {
		if (!text || archived) return;
		onsend(text, dictatedDraft, followup);
		clearSent(text);
	}

	// On touch/mobile, a bare Enter should insert a newline (the on-screen
	// keyboard's return key is easy to hit by accident) — send only via the Send
	// button or Ctrl/Cmd+Enter. On desktop, Enter sends and Shift+Enter newlines.
	const coarsePointer =
		typeof window !== 'undefined' &&
		typeof window.matchMedia === 'function' &&
		window.matchMedia('(pointer: coarse)').matches;

	async function editSelection(edit: typeof wrapRedacted) {
		const el = scroll.textarea;
		if (!el) return;
		const next = edit(input, el.selectionStart, el.selectionEnd);
		input = next.text;
		resetHistoryNav();
		await tick();
		el.setSelectionRange(next.selStart, next.selEnd);
	}

	// Plain Enter is the Textarea's `submitOn`; only history nav, the
	// always-available mod+Enter chord, the redact wrap and the quote toggle are
	// handled here.
	function onKey(e: KeyboardEvent) {
		if (e.key === 'Escape' && writing && !typed) {
			e.preventDefault();
			e.stopPropagation();
			void closeField();
			return;
		}
		if (e.key.toLowerCase() === 'r' && e.shiftKey && (e.ctrlKey || e.metaKey) && !e.altKey) {
			e.preventDefault();
			void editSelection(wrapRedacted);
			return;
		}
		// Shift is let through: some layouts need it to type a slash.
		if (e.key === '/' && (e.ctrlKey || e.metaKey) && !e.altKey) {
			e.preventDefault();
			void editSelection(toggleQuote);
			return;
		}
		if (nav.handleKey(e)) return;
		if (e.key === 'Enter' && !coarsePointer && (e.ctrlKey || e.metaKey)) {
			e.preventDefault();
			submit();
		}
	}
</script>

<div
	class="composer"
	data-journey="composer"
	{@attach composerClearance}
	{@attach pickGuard}
	class:dropping={att.dragActive}
	onfocusin={() => {
		focused = true;
		pushToTalk.focus(mediaButton);
	}}
	onfocusout={() => (focused = false)}
>
	{#if archived}
		<ArchivedActions
			{onNewFromScript}
			{onFork}
			{onResume}
			onFollowup={onFollowup ? () => onFollowup() : undefined}
		/>
	{:else}
		<!-- Failed sends surface inline on the message bubble itself (red +
		     Retry), so there's no separate composer banner. -->
		{#if schedulingOn}
			<div class="scheduled" bind:this={scheduledEl}><ScheduledMessages sessionId={session.id} {archived} /></div>
		{/if}
		{#if supportsAttachments && (att.files.length || att.images.pending.length)}
			<div class="attachments">
				<AttachmentList {att} />
			</div>
		{/if}
		{#if coldOffer}
			<div class="cold-offer" data-testid="cold-offer">
				<Text tone="muted" size="sm">
					{#if route === 'launch'}
						{m.composer_followup_auto_offer()}
						<Button variant="link" size="sm" onclick={sendHere}
							>{m.composer_followup_send_here_link()}</Button
						>
					{:else}
						{m.composer_followup_offer()}
						<Button variant="link" size="sm" onclick={followup}>{m.composer_followup_start()}</Button>
					{/if}
				</Text>
				<IconButton
					icon="x"
					variant="ghost"
					box="xs"
					label={m.composer_followup_dismiss()}
					onclick={() => (coldOfferDismissed = session.id)}
				/>
			</div>
		{/if}
		{#if offline}
			<MachineOfflineNotice machine={offline} />
		{/if}
		<RedactedChips text={input} bind:revealed />
		<SpeechCapsHint />
		{#snippet leadingTools()}
			<span class="tools" bind:offsetWidth={leadW}>
				{#if supportsAttachments}
					<IconButton
						box="md"
						size={20}
						variant="ghost"
						label={m.composer_attach_files()}
						title={m.composer_attach_files()}
						data-journey="attach"
						onclick={() => filePicker?.click()}
					>
						<path
							d="m16 6-8.414 8.586a2 2 0 0 0 2.829 2.829l8.414-8.586a4 4 0 1 0-5.657-5.657l-8.379 8.551a6 6 0 1 0 8.485 8.485l8.379-8.551"
						/>
					</IconButton>
					<input
						bind:this={filePicker}
						type="file"
						multiple
						hidden
						onchange={(e) => {
							const input = e.currentTarget;
							if (input.files?.length) addFiles([...input.files]);
							input.value = '';
						}}
					/>
				{/if}
				{#if voiceEnabled}
					<VoiceControls {dictation} {session} live={voiceLive ? live : undefined} onlive={onvoicelive} />
				{/if}
			</span>
		{/snippet}
		<!-- The `#` session-mention panel opens as a dropup above the field
		     (the composer is pinned to the bottom of the drawer). -->
		<div
			class="field"
			bind:this={fieldEl}
			onfocusin={(e) => {
				if (voiceLive && e.target === scroll.textarea) writing = true;
			}}
			onfocusout={onFieldBlur}
		>
			<InputGroup leading={supportsAttachments || voiceEnabled ? leadingTools : undefined}>
				<div class:covered={callLine}>
					<PromptField
						att={supportsAttachments ? att : undefined}
						bind:value={input}
						bind:el={scroll.textarea}
						excludeId={session.id}
						{revealed}
						placement="up"
						rows={1}
						autoresize
						resize="top"
						maxHeight="40vh"
						submitOn={coarsePointer ? 'mod-enter' : 'enter'}
						onsubmit={submit}
						data-journey="message"
						aria-label={m.a11y_composer_message()}
						placeholder={coarsePointer
							? m.composer_placeholder_message()
							: m.composer_placeholder_message_enter()}
						onkeydown={onKey}
						oninput={() => resetHistoryNav()}
					/>
				</div>
				{#snippet trailing()}
					<!-- svelte-ignore a11y_no_static_element_interactions -->
					<span
						class="trail"
						bind:this={trailEl}
						bind:offsetWidth={trailW}
						onmousedown={(e) => {
							if (writing) e.preventDefault();
						}}
					>
						{#if live && callLine}
							<Button
								size="sm"
								aria-label={callMuted ? m.voice_live_unmute() : m.voice_live_mute()}
								title={callMuted ? m.voice_live_unmute() : m.voice_live_mute()}
								onclick={() => live.toggleMute()}
							>
								{callMuted ? m.composer_voice_unmute() : m.composer_voice_mute()}
							</Button>
						{:else if dictation.active}
							<Button
								variant="primary"
								size="sm"
								disabled={dictation.phase === 'transcribing'}
								title={m.voice_dictate_stop()}
								onclick={() => dictation.send()}
							>
								{m.composer_send()}
							</Button>
						{:else}
							<SendButton
								items={scheduleItems}
								disabled={att.uploading ||
									att.images.pending.length > 0 ||
									(!input.trim() && att.files.length === 0)}
								uploading={att.uploading}
								cacheCold={cache.cold}
								coldImminent={cache.imminent}
								coldCountdownSecs={cache.countdownSecs}
								{burstTokens}
								{autoFollowupTokens}
								{route}
								{launching}
								menu={schedulingOn || coldItems !== null || autoFollowupTokens !== null}
								armed={focused || !!input.trim() || att.files.length > 0}
								archiveWhenDone={route === 'send' ? session.id : null}
								onclick={submit}
							/>
						{/if}
					</span>
				{/snippet}
			</InputGroup>
			{#if dictation.active || callLine}
				<ComposerVoiceOverlay
					{dictation}
					live={callLine ? live : undefined}
					lead={leadW}
					trail={trailW}
					bind:lineButton
					onopen={openField}
					onpaste={pasteOnLine}
				/>
			{/if}
		</div>
	{/if}
</div>

{#if customOpen}
	<ScheduleCustomModal
		now={cache.now}
		bind:value={customValue}
		onconfirm={scheduleCustom}
		onclose={() => (customOpen = false)}
	/>
{/if}

<style>
	.composer {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3) calc(var(--sp-3) + var(--safe-bottom));
		border-top: 1px solid var(--border);
		background: var(--bg-elevated);
	}
	@media (max-width: 959px) {
		.composer {
			padding: var(--sp-2) var(--sp-2) calc(var(--sp-2) + var(--safe-bottom));
		}
	}
	.scheduled:empty {
		display: none;
	}
	/* Highlight the composer while a file drag hovers the conversation pane. */
	.composer.dropping {
		outline: 2px dashed var(--c-blue);
		outline-offset: -2px;
		background: color-mix(in srgb, var(--c-blue) 8%, var(--bg-elevated));
	}
	.cold-offer {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-2);
	}
	.attachments {
		width: 100%;
	}
	.tools {
		display: inline-flex;
		align-items: center;
	}
	.field {
		position: relative;
	}
	/* Under the line of the call: out of the tab order, its height kept. */
	.covered {
		visibility: hidden;
	}
	.trail {
		display: flex;
		align-items: stretch;
	}
</style>
