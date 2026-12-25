/** Whose messages and drafts this browser keeps: the last person signed in. */
export const OWNER_KEY = 'cctui_owner';

/** Whom this page belongs to, also once their sign-in is over. */
let person: string | null = null;

/** `undefined`: the storage can't be read. */
function stored(): string | null | undefined {
	try {
		return localStorage.getItem(OWNER_KEY);
	} catch {
		return undefined;
	}
}

export const owner = {
	stored,
	get person() {
		return person;
	},

	set(id: string | null) {
		person = id;
		try {
			if (id) localStorage.setItem(OWNER_KEY, id);
			else localStorage.removeItem(OWNER_KEY);
		} catch {
			/* blocked storage: nothing is kept there either */
		}
	},

	/** False once they signed out or somebody else signed in, in any tab:
	 *  nothing of this page is then written or sent. */
	holds(): boolean {
		const kept = stored();
		return person === null || kept === undefined || kept === person;
	}
};
