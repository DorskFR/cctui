import { untrack } from 'svelte';
import type { UserAction } from '@bindings/UserAction';

/** How long Undo is offered. */
export const UNDO_MS = 6000;

/** When Undo ends, by answer, on this device's own clock: from the moment the
 *  page heard of the answer, wherever it is shown. */
const ends = new Map<string, number>();

function endOf(a: UserAction, ms: number): number {
	const key = `${a.id} ${a.undo_until}`;
	const known = ends.get(key);
	if (known !== undefined) return known;
	const end = Date.now() + ms;
	ends.set(key, end);
	return end;
}

/** The items just answered, for as long as the answer can be taken back.
 *  Construct during component init: it opens an effect. */
export class UndoClock {
	#now = $state(Date.now());
	readonly ids: ReadonlySet<string> = $derived.by(() => {
		const now = Math.max(this.#now, untrack(() => Date.now()));
		return new Set(this.#items().filter((a) => a.undo_until && endOf(a, this.ms) > now).map((a) => a.id));
	});

	constructor(
		private readonly items: () => readonly UserAction[] | undefined,
		private readonly ms = UNDO_MS
	) {
		$effect(() => {
			const open = this.#items().filter((a) => this.ids.has(a.id));
			if (!open.length) return;
			const next = Math.min(...open.map((a) => endOf(a, this.ms)));
			const timer = setTimeout(() => (this.#now = Date.now()), Math.max(0, next - Date.now()) + 20);
			return () => clearTimeout(timer);
		});
	}

	#items(): readonly UserAction[] {
		return this.items() ?? [];
	}
}
