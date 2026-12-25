import { describe, expect, it } from 'vitest';
import {
	effortsFor,
	MACRO_PROMPT_MAX,
	macroProblems,
	macroPromptTooLong,
	macroRunNotice,
	newMacro,
	spawnBodyFor
} from './macros.logic';

describe('macros', () => {
	it('a fresh macro is missing everything but its id', () => {
		expect(macroProblems(newMacro('x'))).toEqual(['title', 'prompt', 'machine', 'cwd']);
	});

	it('the spawn body carries the knobs, binds the pool and asks for auto-archive', () => {
		const body = spawnBodyFor({
			...newMacro('m'),
			title: ' Nettoyage ',
			prompt: 'range ',
			machine_id: 'mach',
			working_dir: ' /srv ',
			model: 'opus',
			effort: 'high',
			pool_id: 'p1',
			permission_mode: 'yolo'
		});
		expect(body).toMatchObject({
			machine_id: 'mach',
			working_dir: '/srv',
			adapter_id: 'claude-code',
			name: 'Nettoyage',
			prompt: 'range',
			model: 'opus',
			effort: 'high',
			permission_mode: 'yolo',
			pool: 'p1',
			auto_account: false,
			auto_archive: true,
			save_draft: false
		});
	});

	it('no pool means the server picks the account', () => {
		const body = spawnBodyFor({ ...newMacro('m'), machine_id: 'a', working_dir: '/x' });
		expect(body.pool).toBeNull();
		expect(body.auto_account).toBe(true);
	});

	it('efforts follow the harness', () => {
		expect(effortsFor('codex')).toEqual(['low', 'medium', 'high', 'xhigh', 'max', 'ultra']);
		expect(effortsFor('claude-code')).toContain('max');
		expect(effortsFor('codex', 'minimal')).toContain('minimal');
	});

	it('a prompt the server would cut off is too long', () => {
		expect(macroPromptTooLong(` ${'é'.repeat(MACRO_PROMPT_MAX)} `)).toBe(false);
		expect(macroPromptTooLong('x'.repeat(MACRO_PROMPT_MAX + 1))).toBe(true);
	});

	it('a run on an offline machine is not called started', () => {
		const mac = { ...newMacro('m'), title: 'Tidy' };
		expect(macroRunNotice(mac, { status: 'dispatched' })).toContain('started');
		expect(macroRunNotice(mac, { status: 'queued' })).toContain('offline');
	});
});
