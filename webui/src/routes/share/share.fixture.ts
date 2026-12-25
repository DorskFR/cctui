export function fakeCaches() {
	const store = new Map<string, Map<string, Response>>();
	const key = (req: string | Request) => new URL(typeof req === 'string' ? req : req.url, 'https://cctui.test').href;
	const caches = {
		has: async (name: string) => store.has(name),
		keys: async () => [...store.keys()],
		delete: async (name: string) => store.delete(name),
		open: async (name: string) => {
			const entries = store.get(name) ?? new Map<string, Response>();
			store.set(name, entries);
			return {
				keys: async () => [...entries.keys()].map((u) => new Request(u)),
				match: async (req: string | Request) => entries.get(key(req))?.clone(),
				delete: async (req: string | Request) => entries.delete(key(req)),
				put: async (req: string | Request, res: Response) => void entries.set(key(req), res)
			};
		}
	};
	return { store, caches: caches as unknown as CacheStorage };
}
