/** One pending "run on another user's personal login?" question at a time;
 *  a new ask cancels the open one. */
export class SharingAsk {
	answer = $state<((confirmed: boolean) => void) | null>(null);

	ask = (): Promise<boolean> => {
		this.answer?.(false);
		return new Promise((resolve) => {
			this.answer = (confirmed) => {
				this.answer = null;
				resolve(confirmed);
			};
		});
	};
}
