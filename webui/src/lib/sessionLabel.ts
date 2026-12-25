/** What to call a session: its name, else its folder, else its id. */
export function sessionLabel(s: { id: string; name?: string | null; working_dir?: string | null }): string {
	return s.name || s.working_dir?.split('/').filter(Boolean).pop() || s.id.slice(0, 8);
}
