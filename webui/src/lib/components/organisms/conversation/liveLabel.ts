import { m } from '#lib/paraglide/messages.js';
import type { LiveVoice, MicWait } from '#lib/voice/liveVoice.svelte.ts';

export function liveLabel(
	voice: Pick<LiveVoice, 'status' | 'muted'> & { asleep?: boolean; paused?: boolean; mic?: MicWait | null }
): string {
	if (voice.asleep && (voice.status === 'listening' || voice.status === 'thinking')) return m.composer_voice_asleep();
	if (voice.muted && voice.status === 'listening') return m.composer_voice_muted();
	if (voice.mic && voice.status === 'listening') {
		return voice.mic === 'opening' ? m.voice_dictate_starting() : m.voice_dictate_no_audio();
	}
	if (voice.paused && voice.status === 'listening') return m.voice_live_paused();
	switch (voice.status) {
		case 'warming':
			return m.voice_live_warming();
		case 'listening':
			return m.voice_live_listening();
		case 'thinking':
			return m.voice_live_thinking();
		case 'speaking':
			return m.voice_live_speaking();
		case 'reconnecting':
			return m.voice_live_reconnecting();
		default:
			return m.voice_live_connecting();
	}
}

export function liveColor(voice: Pick<LiveVoice, 'status'> & { mic?: MicWait | null }): string {
	if (voice.mic === 'unavailable' && voice.status === 'listening') return 'var(--warn)';
	switch (voice.status) {
		case 'speaking':
			return 'var(--role-assistant)';
		case 'thinking':
		case 'warming':
		case 'reconnecting':
			return 'var(--warn)';
		default:
			return 'var(--ok)';
	}
}
