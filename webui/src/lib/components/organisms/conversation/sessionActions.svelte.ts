// Session-action hook. Collects the thin "do X to this session" wrappers:
// rename, archive, interrupt, resume, in-place model switch, auto-approve
// toggle, and the export / copy actions. Side-effects (toasts, lifecycle) live
// here; the header/composer stay presentational and call these via callbacks.
// Follows the ForkController / ScrollController pattern used elsewhere in this
// drawer.
import { errMessage } from '#lib/api.ts';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { AgentEvent } from '@bindings/AgentEvent';
import type { ViewOpts } from './types';
import { onceGone, toasts } from '#lib/toast.svelte.ts';
import { copyText } from '#lib/clipboard.ts';
import { ws } from '#lib/ws.svelte.ts';
import { clearSessionStorage } from '#lib/drafts.ts';
import { downloadConversationHtml, conversationToMarkdown } from '#lib/export.ts';
import { endpoints } from '#lib/queries/index.ts';
import { loadWholeConversation, type ConversationPageFetch } from './wholeConversation';
import { m } from '#lib/paraglide/messages.js';

// The slice of useSessionActions() this hook drives. Kept structural so the
// drawer can pass the query mutations straight through.
export interface SessionActionApi {
	rename: (id: string, name: string) => Promise<unknown>;
	archive: (id: string) => Promise<unknown>;
	unarchive: (id: string) => Promise<unknown>;
	interrupt: (id: string) => Promise<{ command_id: string }>;
	/** Empty from a server that does not report how a resume ended. */
	resume: (id: string) => Promise<{ command_id: string } | undefined>;
	setModel: (id: string, model: string, effort: string) => Promise<{ command_id: string }>;
	setAutoApprove: (id: string, want: boolean) => Promise<unknown>;
}

export interface SessionActionsOpts {
	id: () => string;
	session: () => SessionListItem;
	// Merged history+live stream + the active view toggles — export/copy honor
	// the current filters, so they read these reactively at call time.
	events: () => AgentEvent[];
	view: () => ViewOpts;
	actions: SessionActionApi;
	// Close the drawer (archive / resume both dismiss it on success).
	onclose: () => void;
	fetchPage?: ConversationPageFetch;
}

/** A worker that has to boot first is given 10 s by its daemon, after up to
 *  12 s for the harness's own service. */
const RESUME_ACK_MS = 45_000;

export class SessionActions {
	#opts: SessionActionsOpts;

	constructor(opts: SessionActionsOpts) {
		this.#opts = opts;
	}

	rename = async (name: string) => {
		try {
			await this.#opts.actions.rename(this.#opts.id(), name);
			toasts.ok(m.conversation_renamed());
		} catch (e) {
			toasts.error(errMessage(e));
		}
	};

	archive = async () => {
		const s = this.#opts.session();
		try {
			await this.#opts.actions.archive(this.#opts.id());
			// Nothing is sent to it any more, and what was being written stays until
			// the Undo is gone.
			ws.stopSending(s.id, m.conversation_archived_toast());
			let undone = false;
			// Offer an Undo for as long as the toast is on screen: un-archives the
			// session so it pops back into the live list (the drawer stays closed).
			const said = s.user_actions?.open ? m.archived_questions_stay() : m.conversation_archived_toast();
			const toast = toasts.ok(said, undefined, {
				label: m.toast_undo(),
				run: async () => {
					undone = true;
					await this.#opts.actions.unarchive(s.id);
					toasts.ok(m.sessions_toast_unarchived());
				}
			});
			onceGone(toast, () => {
				if (undone) toasts.dismiss(toast);
				clearSessionStorage(s.id);
				ws.clearDelivery(s.id);
			});
			this.#opts.onclose();
		} catch (e) {
			toasts.error(errMessage(e));
		}
	};

	interrupt = async () => {
		try {
			const res = await this.#opts.actions.interrupt(this.#opts.id());
			// Wait for the adapter to echo back whether the agent actually
			// accepted the interrupt, rather than fire-and-forget.
			// A timeout is not a hard failure — the interrupt may still have
			// landed — so phrase it as unconfirmed. Interrupts settle fast, so
			// a short wait suffices.
			const ack = await ws.awaitCommand(res.command_id, 8_000);
			if (ack.ok) {
				toasts.ok(m.conversation_interrupted());
			} else if (ack.timedOut) {
				toasts.info(m.conversation_interrupt_unconfirmed());
			} else {
				// Daemon detail (e.g. "no turn in flight", codex -32602) rides on
				// `error`; keep the generic label as prefix so the toast is still
				// recognisable as the Stop outcome.
				toasts.error(
					ack.error ? `${m.conversation_interrupt_failed()}: ${ack.error}` : m.conversation_interrupt_failed()
				);
			}
		} catch (e) {
			toasts.error(errMessage(e));
		}
	};

	// Keyboard "archive" chord (⌘/Ctrl+E): interrupt any in-flight turn
	// first, then archive. The interrupt is best-effort and fire-and-forget here
	// — archiving dismisses the drawer regardless, so we don't block it on the 8s
	// ack the manual Stop button waits for. Only fires the interrupt when the
	// session is actually warm (`liveness === 'active'`); a dead/stale session
	// has nothing to stop.
	stopAndArchive = async () => {
		const s = this.#opts.session();
		if (s.liveness === 'active') {
			try {
				await this.#opts.actions.interrupt(this.#opts.id());
			} catch {
				// Best effort — proceed to archive even if the interrupt request fails.
			}
		}
		await this.archive();
	};

	resume = async () => {
		try {
			const res = await this.#opts.actions.resume(this.#opts.id());
			this.#opts.onclose();
			if (!res?.command_id) {
				toasts.ok(m.conversation_resume_dispatched());
				return;
			}
			const pending = toasts.info(m.conversation_resuming(), 0);
			const ack = await ws.awaitCommand(res.command_id, RESUME_ACK_MS);
			toasts.dismiss(pending);
			if (ack.ok) toasts.ok(m.conversation_resumed());
			else if (ack.timedOut) toasts.info(m.conversation_resume_unconfirmed());
			else toasts.error(m.conversation_resume_failed({ error: ack.error ?? '?' }));
		} catch (e) {
			toasts.error(errMessage(e));
		}
	};

	// In-place model/effort switch, codex only — the editor UI lives in
	// DrawerHeader, this just dispatches the change. Awaits the adapter's ack
	// so a rejected change surfaces as an error instead of a false
	// "Model updated"; the chip itself flips off the daemon's Status echo.
	setModel = async (model: string, effort: string) => {
		try {
			const res = await this.#opts.actions.setModel(this.#opts.id(), model, effort);
			const ack = await ws.awaitCommand(res.command_id, 8_000);
			if (ack.ok) {
				toasts.ok(m.conversation_model_updated());
			} else if (ack.timedOut) {
				toasts.info(m.conversation_model_unconfirmed());
			} else {
				toasts.error(ack.error ?? m.conversation_model_failed());
			}
		} catch (e) {
			toasts.error(errMessage(e));
		}
	};

	toggleAutoApprove = async () => {
		const want = !this.#opts.session().auto_approve;
		try {
			await this.#opts.actions.setAutoApprove(this.#opts.id(), want);
		} catch (e) {
			toasts.error(errMessage(e));
		}
	};

	// Every event of the session, not only the pages loaded in the drawer,
	// with a running count while a long session is still being fetched.
	#allEvents = async (): Promise<AgentEvent[]> => {
		let toast: number | null = null;
		const fetchPage: ConversationPageFetch =
			this.#opts.fetchPage ?? ((id, q) => endpoints.conversation(id, q));
		try {
			return await loadWholeConversation(this.#opts.id(), this.#opts.events(), fetchPage, (count) => {
				if (toast !== null) toasts.dismiss(toast);
				toast = toasts.info(m.conversation_export_loading({ count }), 0);
			});
		} finally {
			if (toast !== null) toasts.dismiss(toast);
		}
	};

	// Export the transcript as a self-contained HTML file, gated by the
	// current view toggles and themed with the active palette.
	export = async () => {
		try {
			const events = await this.#allEvents();
			downloadConversationHtml(this.#opts.session(), events, this.#opts.view());
			toasts.ok(m.conversation_transcript_downloaded());
		} catch (e) {
			toasts.error(errMessage(e));
		}
	};

	// Copy the whole conversation as Markdown, honoring the
	// current view filters.
	copyMarkdown = async () => {
		try {
			const events = await this.#allEvents();
			const md = conversationToMarkdown(this.#opts.session(), events, this.#opts.view());
			await copyText(md, m.conversation_copied_markdown());
		} catch (e) {
			toasts.error(m.conversation_copy_failed({ message: errMessage(e) }));
		}
	};

	// Copy the session's stable, shareable URL.
	copyLink = async () => {
		const url = `${location.origin}/sessions?session=${this.#opts.id()}`;
		await copyText(url, m.conversation_link_copied());
	};
}
