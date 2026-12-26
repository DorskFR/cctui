/** Takes items off a list at once and tells the server only when Undo is over:
 *  the server has no way back. */
export class DismissLater {
	/** Taken off, not told yet. */
	ids = $state.raw<string[]>([]);
	private timer: ReturnType<typeof setTimeout> | null = null;

	constructor(
		private readonly tell: (ids: string[]) => Promise<unknown>,
		private readonly undoMs = 6000
	) {}

	add(ids: string[]) {
		this.flush();
		if (ids.length === 0) return;
		this.ids = ids;
		this.timer = setTimeout(() => this.flush(), this.undoMs);
	}

	undo() {
		this.stop();
		this.ids = [];
	}

	/** Tells now, as when the page is left. */
	flush() {
		this.stop();
		const ids = this.ids;
		if (ids.length === 0) return;
		// Off the list until the server's own list lacks them.
		void this.tell(ids).finally(() => {
			if (this.ids === ids) this.ids = [];
		});
	}

	private stop() {
		if (this.timer) clearTimeout(this.timer);
		this.timer = null;
	}
}
