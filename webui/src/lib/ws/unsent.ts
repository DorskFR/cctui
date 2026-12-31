import type { SendFollowup } from '@bindings/SendFollowup';
import { owner } from '../owner';

/** A message the server has not confirmed, as this browser keeps it. */
export interface UnsentMessage {
	/** The `ts` of its bubble: its identity within the session. */
	ts: number;
	text: string;
	turnId?: string;
	dictated?: boolean;
	followup?: SendFollowup;
	/** The prompt it was typed as an answer to. */
	promptId?: string;
	typed?: boolean;
	/** The page that is sending it. */
	page: string;
}

const key = (sid: string) => `cctui_unsent_${sid}`;
const lockOf = (page: string) => `cctui_page_${page}`;
const PAGE = Math.random().toString(36).slice(2);

let announced = false;
/** Held until this page is gone, however it goes: other tabs leave alone what a
 *  living one is still sending. */
function announce() {
	if (announced) return;
	announced = true;
	void globalThis.navigator?.locks?.request(lockOf(PAGE), () => new Promise(() => {}));
}

function read(sid: string): UnsentMessage[] {
	try {
		const all: unknown = JSON.parse(localStorage.getItem(key(sid)) ?? '[]');
		return Array.isArray(all) ? all : [];
	} catch {
		return [];
	}
}

function write(sid: string, all: UnsentMessage[]) {
	if (!owner.holds()) return;
	try {
		if (all.length) localStorage.setItem(key(sid), JSON.stringify(all));
		else localStorage.removeItem(key(sid));
	} catch {
		/* quota / blocked storage: the message lives as long as the page */
	}
}

export const unsent = {
	keep(sid: string, message: Omit<UnsentMessage, 'page'>) {
		announce();
		write(sid, [...read(sid).filter((u) => u.ts !== message.ts), { ...message, page: PAGE }]);
	},

	/** Whether it was still there: of two that take the same one, one gets it. */
	forget(sid: string, ts: number): boolean {
		const all = read(sid);
		const rest = all.filter((u) => u.ts !== ts);
		if (rest.length === all.length) return false;
		write(sid, rest);
		return true;
	},

	clear(sid: string) {
		write(sid, []);
	},

	/** What pages that are gone left behind. */
	async orphans(sid: string): Promise<UnsentMessage[]> {
		const others = read(sid).filter((u) => u.page !== PAGE);
		if (!others.length) return [];
		const held = await globalThis.navigator?.locks?.query().catch(() => null);
		const alive = new Set(held?.held?.map((l) => l.name));
		return others.filter((u) => !alive.has(lockOf(u.page)));
	}
};
