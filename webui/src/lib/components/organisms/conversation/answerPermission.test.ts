// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from 'vitest';
import { m } from '#lib/paraglide/messages.js';
import { toasts } from '#lib/toast.svelte.ts';
import { ws } from '#lib/ws.svelte.ts';
import { answerPermission } from './answerPermission';

afterEach(() => vi.restoreAllMocks());

it('says when the answer to a permission was not sent, and only then', () => {
	const told = vi.spyOn(toasts, 'error').mockImplementation(() => 0 as never);
	const respond = vi.spyOn(ws, 'respondPermission').mockReturnValue(true);
	expect(answerPermission('s-1', 'r-1', true, 'always')).toBe(true);
	expect(respond).toHaveBeenCalledWith('s-1', 'r-1', true, 'always');
	expect(told).not.toHaveBeenCalled();

	respond.mockReturnValue(false);
	expect(answerPermission('s-1', 'r-1', false)).toBe(false);
	expect(told).toHaveBeenCalledWith(m.waiting_not_sent());
});
