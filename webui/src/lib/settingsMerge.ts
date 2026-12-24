type Plain = Record<string, unknown>;

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const isPlain = (v: unknown): v is Plain => typeof v === 'object' && v !== null && !Array.isArray(v);

/** What names an entry of a settings list: macros, deny rules, scrub patterns. */
const NAMES = ['id', 'rule', 'regex', 'name'];

/** The entries by name, or null when not every one has a name of its own. */
function named(list: unknown[], name: string): Map<string, unknown> | null {
	const out = new Map<string, unknown>();
	for (const entry of list) {
		const key = isPlain(entry) ? entry[name] : undefined;
		if (typeof key !== 'string' || !key || out.has(key)) return null;
		out.set(key, entry);
	}
	return out;
}

function mergeLists(base: unknown[], here: unknown[], there: unknown[]): unknown[] {
	for (const name of NAMES) {
		const [b, h, t] = [base, here, there].map((list) => named(list, name));
		if (!b || !h || !t) continue;
		const out: unknown[] = [];
		for (const key of new Set([...t.keys(), ...h.keys()])) {
			const merged = mergeEdits(b.get(key), h.get(key), t.get(key));
			if (merged !== undefined) out.push(merged);
		}
		return out;
	}
	return here;
}

/** The changes made here since `base`, on top of the copy saved from elsewhere.
 *  Where both changed the same value, the one from here wins. */
export function mergeEdits(base: unknown, here: unknown, there: unknown): unknown {
	if (same(here, base)) return there;
	if (same(there, base)) return here;
	if (Array.isArray(here) && Array.isArray(there)) return mergeLists(Array.isArray(base) ? base : [], here, there);
	if (!isPlain(here) || !isPlain(there)) return here;
	const from = isPlain(base) ? base : {};
	const out: Plain = {};
	for (const key of new Set([...Object.keys(there), ...Object.keys(here)])) {
		const merged = mergeEdits(from[key], here[key], there[key]);
		if (merged !== undefined) out[key] = merged;
	}
	return out;
}
