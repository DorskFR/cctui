// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, it } from 'vitest';
import AutoModePage from './AutoModePage.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render(settings: Record<string, unknown>) {
	const props = $state({ settings });
	comp = mount(AutoModePage, {
		target: document.body,
		props: {
			get settings() {
				return props.settings;
			},
			set settings(v) {
				props.settings = v;
			}
		}
	});
	flushSync();
	return props;
}
const list = (name: string) => document.querySelector<HTMLElement>(`[data-auto-list="${name}"]`)!;

it('writes one rule per line beside the built-in ones', () => {
	const props = render({});
	const box = list('allow').querySelector('textarea')!;
	box.value = 'Push to acme/widgets\n\nRead the staging logs\n';
	box.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
	expect($state.snapshot(props.settings)).toEqual({
		autoMode: { allow: ['$defaults', 'Push to acme/widgets', 'Read the staging logs'] }
	});
	expect(box.value).toBe('Push to acme/widgets\n\nRead the staging logs\n');
	expect(document.querySelector('[data-auto-replaced]')).toBeNull();
});

it('warns while the built-in rules are off', () => {
	render({ autoMode: { hard_deny: ['Never deploy'] } });
	expect(list('hard_deny').querySelector('[data-auto-replaced]')).not.toBeNull();
	expect(list('allow').querySelector('[data-auto-replaced]')).toBeNull();
});
