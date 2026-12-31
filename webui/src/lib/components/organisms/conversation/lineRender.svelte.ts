import type { AgentEvent } from '@bindings/AgentEvent';
import { highlightBlock, renderMarkdown } from '#lib/markdown.ts';
import { highlightTerms } from '#lib/search.ts';
import { headHiddenByFilter } from './headHidden';
import { createLineBuilder, type DeliveryState, type LineBuildCtx } from './lines';
import type { Draft } from '#lib/ws/liveText.ts';
import { PENDING_MARK_KEY, threadLines, type ThreadSegment } from './threadView';
import type { Line, MsgCategory, ViewOpts } from './types';

export const isMachineUuid = (v: string) =>
	/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(v);

/** A code block still being written is drawn as one. */
export function closeFence(text: string): string {
	return (text.match(/```/g)?.length ?? 0) % 2 ? `${text}\n\`\`\`` : text;
}

export interface LineRendererOpts {
	id: () => string;
	machineId: () => string;
	view: () => ViewOpts;
	highlight: () => string[];
	events: () => AgentEvent[];
	scheduledTurns: () => LineBuildCtx['scheduledTurns'];
	pending: () => DeliveryState['pending'];
	handed?: () => DeliveryState['handed'];
	failed: () => DeliveryState['failed'];
	retrying: () => DeliveryState['retrying'];
	askPreamble: () => string | null | undefined;
	planPreamble: () => string | null | undefined;
	/** Earlier generations of a follow-up line, rendered above `events`. */
	prior?: () => readonly ThreadSegment[];
}

export class LineRenderer {
	#o: LineRendererOpts;
	#build = createLineBuilder();
	#segmentBuilds = new Map<string, { build: ReturnType<typeof createLineBuilder>; ctx: LineBuildCtx }>();
	#ctx: LineBuildCtx;

	constructor(o: LineRendererOpts) {
		this.#o = o;
		// Getters, not snapshots: the toggles are read at build time so `lines`
		// re-runs when they flip.
		this.#ctx = {
			visible: (c: MsgCategory) => o.view().msgFilter[c],
			renderMarkdown: (s, sessionId) => this.#markdown(s, sessionId),
			renderOwn: (s) => this.#markdown(s, undefined, true),
			renderCode: (text, lang) => this.hl(highlightBlock(text, lang)),
			get prettyJson() {
				return o.view().prettyJson;
			},
			get prettyDiff() {
				return o.view().prettyDiff;
			},
			get scheduledTurns() {
				return o.scheduledTurns();
			},
			get renderKey() {
				return `${o.view().prettyTables}|${o.id()}|${o.machineId()}`;
			}
		};
	}

	// Search terms to highlight inline, set when opened from a search.
	hl = (html: string): string => {
		const terms = this.#o.highlight();
		return terms.length ? highlightTerms(html, terms) : html;
	};

	// Local file paths link to the machine read-file route only when
	// `machine_id` is the machine UUID (daemon sessions); legacy
	// hostname-valued rows keep paths as text.
	#markdown = (s: string, sessionId = this.#o.id(), own = false): string => {
		const machineId = this.#o.machineId();
		return this.hl(
			renderMarkdown(s, {
				tables: this.#o.view().prettyTables,
				sessionId,
				machineId: isMachineUuid(machineId) ? machineId : undefined,
				own
			})
		);
	};

	/** The lines of answers still being written, drawn as their finished message will be. */
	draftLines = (drafts: readonly Draft[]): Line[] => {
		if (!drafts.length || !this.#ctx.visible('assistant')) return [];
		const drawn = (d: Draft) =>
			d.done && this.lines.some((l) => l.role === 'assistant' && l.ts === d.ts && l.text === d.text);
		return drafts
			.filter((d) => d.text.trim() && !drawn(d))
			.map((d) => ({
				key: `draft:${d.id}`,
				role: 'assistant' as const,
				ts: d.ts,
				html: this.#markdown(closeFence(d.text)),
				text: d.text,
				draft: true
			}));
	};

	/** One memoized builder per session, so a live head event never re-renders
	 *  the earlier generations. Pictures and file links belong to the session
	 *  that posted them. */
	segmentLines = (seg: Pick<ThreadSegment, 'sessionId' | 'events'>): Line[] => {
		let own = this.#segmentBuilds.get(seg.sessionId);
		if (!own) {
			const pending = seg.sessionId === PENDING_MARK_KEY;
			const ctx: LineBuildCtx = pending
				? this.#ctx
				: Object.create(this.#ctx, {
						renderMarkdown: { value: (s: string, sessionId = seg.sessionId) => this.#markdown(s, sessionId) },
						renderOwn: { value: (s: string) => this.#markdown(s, seg.sessionId, true) }
					});
			own = { build: createLineBuilder(), ctx };
			this.#segmentBuilds.set(seg.sessionId, own);
		}
		return own.build(seg.events, own.ctx);
	};

	priorLines: Line[] = $derived.by(() => {
		const segments = this.#o.prior?.() ?? [];
		const keep = new Set(segments.map((s) => s.sessionId));
		for (const id of this.#segmentBuilds.keys()) if (!keep.has(id)) this.#segmentBuilds.delete(id);
		return threadLines(segments, this.segmentLines);
	});

	lines: Line[] = $derived.by(() =>
		this.#build(this.#o.events(), this.#ctx, {
			pending: this.#o.pending(),
			handed: this.#o.handed?.(),
			failed: this.#o.failed(),
			retrying: this.#o.retrying()
		})
	);
	// What the filter drops ahead of the first rendered row, so the head of the
	// transcript is never silently empty.
	headHidden = $derived.by(() => headHiddenByFilter(this.#o.events(), this.#ctx));
	askPreambleHtml = $derived.by(() => {
		const p = this.#o.askPreamble();
		return p ? this.hl(renderMarkdown(p)) : null;
	});
	planPreambleHtml = $derived.by(() => {
		const p = this.#o.planPreamble();
		return p ? this.hl(renderMarkdown(p)) : null;
	});
}
