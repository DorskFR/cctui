let held = $state<readonly string[] | undefined>(undefined);

export function setMyScopes(next: readonly string[]): void {
	held = next;
}

/** The signed-in credential's effective scopes; `undefined` until `/me` answers. */
export function myScopes(): readonly string[] | undefined {
	return held;
}
