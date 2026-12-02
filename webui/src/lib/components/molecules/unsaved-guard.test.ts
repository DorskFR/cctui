import { describe, expect, it } from 'vitest';
import { guardVerdict, resumeOf, type LeaveAttempt } from './unsaved-guard';

const ORIGIN = 'https://cctui.test';
const url = (path: string, origin = ORIGIN) => new URL(path, origin);
const nav = (over: Partial<LeaveAttempt> = {}): LeaveAttempt => ({
	type: 'link',
	to: url('/accounts'),
	willUnload: false,
	...over
});

describe('guardVerdict', () => {
	it('lets every navigation through when nothing is unsaved', () => {
		expect(guardVerdict(false, nav())).toBe('pass');
		expect(guardVerdict(false, nav({ type: 'leave', to: null, willUnload: true }))).toBe('pass');
	});

	it('asks before an in-app link, goto or back button drops unsaved changes', () => {
		expect(guardVerdict(true, nav())).toBe('ask');
		expect(guardVerdict(true, nav({ type: 'goto' }))).toBe('ask');
		expect(guardVerdict(true, nav({ type: 'popstate', delta: -1 }))).toBe('ask');
	});

	it('hands a reload or tab close to the browser prompt', () => {
		expect(guardVerdict(true, nav({ type: 'leave', to: null, willUnload: true }))).toBe('native');
	});

	it('asks in-app before a link to another site unloads the page', () => {
		expect(guardVerdict(true, nav({ to: url('/', 'https://elsewhere.test'), willUnload: true }))).toBe(
			'ask'
		);
	});

	it('lets a navigation the editor survives through, such as a tab change', () => {
		const stays = (to: URL) => to.pathname.startsWith('/accounts/a1/providers/p1');
		expect(guardVerdict(true, nav({ to: url('/accounts/a1/providers/p1/limits') }), stays)).toBe('pass');
		expect(guardVerdict(true, nav({ to: url('/accounts/a1') }), stays)).toBe('ask');
	});
});

describe('resumeOf', () => {
	it('replays a back or forward step through history', () => {
		expect(resumeOf(nav({ type: 'popstate', delta: -2 }), ORIGIN)).toEqual({ kind: 'history', delta: -2 });
	});

	it('routes an in-app target through the client router', () => {
		const to = url('/accounts/a1');
		expect(resumeOf(nav({ to }), ORIGIN)).toEqual({ kind: 'goto', url: to });
	});

	it('loads another site with a full page load', () => {
		const to = url('/x', 'https://elsewhere.test');
		expect(resumeOf(nav({ to, willUnload: true }), ORIGIN)).toEqual({ kind: 'assign', url: to });
	});

	it('has nothing to resume without a target', () => {
		expect(resumeOf(nav({ to: null }), ORIGIN)).toBeNull();
	});
});
