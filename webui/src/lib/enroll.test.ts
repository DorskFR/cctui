import { describe, expect, it } from 'vitest';
import { enrollCommand, enrollScopes } from './enroll';

const version = { version: '0.36.0-beta.47', repo_url: 'https://github.com/DorskFR/cctui' };

describe('the enroll command', () => {
	it("takes the installer of the server's own release, betas included", () => {
		expect(enrollCommand(version, 'https://cctui.example.net', 'cctui_u_x')).toBe(
			'curl -fsSL https://github.com/DorskFR/cctui/releases/download/v0.36.0-beta.47/install.sh' +
				' | sh -s -- --server-url https://cctui.example.net --token cctui_u_x'
		);
	});

	it('shows no token until there is one', () => {
		expect(enrollCommand(undefined, 'https://c', null)).toMatch(/--token …$/);
	});

	it("never carries admin, and never more than the person holds", () => {
		expect(enrollScopes(['admin', 'dispatch', 'enroll', 'read', 'spawn'])).toEqual([
			'read',
			'spawn',
			'dispatch',
			'enroll'
		]);
		expect(enrollScopes(['read', 'enroll'])).toEqual(['read', 'enroll']);
	});
});
