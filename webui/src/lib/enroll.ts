import type { VersionInfo } from '@bindings/VersionInfo';

/** Long enough to walk over to the other machine. The machine's own key does
 *  not expire with it. */
export const ENROLL_TOKEN_MINUTES = 15;

const TOKEN_SLOT = '…';

/** What the token must hold: `enroll`, and all a machine may do, since a
 *  machine never gets more than the token that enrolled it. */
export const enrollScopes = (held: readonly string[]): string[] =>
	['read', 'spawn', 'dispatch', 'enroll'].filter((s) => held.includes(s));

/** One line for a shell on the machine to enroll. It takes the installer of the
 *  server's own release, so both run the same version. */
export function enrollCommand(
	version: Pick<VersionInfo, 'version' | 'repo_url'> | undefined,
	serverUrl: string,
	token: string | null
): string {
	const repo = version?.repo_url || 'https://github.com/DorskFR/cctui';
	const release = version ? `download/v${version.version}` : 'latest/download';
	return `curl -fsSL ${repo}/releases/${release}/install.sh | sh -s -- --server-url ${serverUrl} --token ${token ?? TOKEN_SLOT}`;
}
