/** The bars of a metered `VoiceWave` as parts of its height, oldest first; [] while it only moves. */
export function waveHeights(root: ParentNode | null | undefined = document): number[] {
	const d = root?.querySelector('.wave path')?.getAttribute('d') ?? '';
	return [...d.matchAll(/M[\d.]+ ([\d.]+)V([\d.]+)/g)].map(([, from, to]) => (Number(to) - Number(from) + 3) / 24);
}
