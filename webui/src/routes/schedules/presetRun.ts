import type { LaunchPreset } from '@bindings/LaunchPreset';
import type { PresetRun } from '@bindings/PresetRun';
import { runPresetConfirmed, sendOrConfirm } from '#lib/components/organisms/spawn/sharingConfirm.ts';

/** Run `preset` now; a run on another user's personal harness login is resent
 *  only once `ask` confirms. `null` when cancelled, and nothing was queued. */
export function runOrConfirm(
	preset: Pick<LaunchPreset, 'id' | 'machine_id'>,
	run: (id: string) => Promise<PresetRun>,
	ask: () => Promise<boolean>,
	confirmed: typeof runPresetConfirmed = runPresetConfirmed
): Promise<PresetRun | null> {
	return sendOrConfirm(
		() => run(preset.id),
		() => confirmed(preset.id, preset.machine_id ?? ''),
		ask
	);
}
