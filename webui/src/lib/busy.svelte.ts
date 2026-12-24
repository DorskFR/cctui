import { errMessage } from "./api";
import { toasts } from "./toast.svelte";

/** A user action in flight: `on` while it runs, a toast when it fails. */
export class Busy {
  on = $state(false);

  async run<T>(work: () => Promise<T>): Promise<T | undefined> {
    this.on = true;
    try {
      return await work();
    } catch (e) {
      toasts.error(errMessage(e));
      return undefined;
    } finally {
      this.on = false;
    }
  }
}
