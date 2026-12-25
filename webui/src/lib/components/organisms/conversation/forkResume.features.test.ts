import { describe, expect, it } from 'vitest';
import pane from '../ConversationPane.svelte?raw';
import overlays from './PaneOverlays.svelte?raw';
import menu from './DrawerMenu.svelte?raw';
import meta from './HeaderMeta.svelte?raw';

describe('fork and resume follow machine spawn', () => {
	it('gates every fork and resume entry point of the pane on the feature', () => {
		expect(pane).toContain("const canFork = $derived(hasFeature('machine_spawn'));");
		expect(pane).toContain('canFork && p.harnessCaps.fork && (!archived || forksTranscript)');
		expect(pane).toContain('const harnessResumes = $derived(canFork && p.harnessCaps.resume);');
		expect(pane).toContain('const forkable = $derived(harnessForks && forksTranscript && !archived);');
		expect(pane).toContain('onfork={harnessForks ? fork.openDialog : undefined}');
		expect(pane).toContain('onFork={harnessForks ? fork.openDialog : undefined}');
		expect(pane).toContain('onResume={harnessResumes ? sa.resume : undefined}');
		expect(overlays).toContain('{#if forkSelect.active && canFork}');
		expect(overlays).toContain('{#if fork.open && canFork}');
	});

	it('drops the header fork entry and the fork-to-change-model chip without a handler', () => {
		expect(menu).toContain('const forkAction = $derived(onforkselect ?? onfork);');
		expect(menu).toMatch(/\.\.\.\(forkAction\s*\?\s*\[\s*\{\s*label: m\.drawer_fork_label\(\)/);
		expect(meta).toContain('onfork?: () => void;');
		expect(meta).toContain('&& !onfork}');
	});
});
