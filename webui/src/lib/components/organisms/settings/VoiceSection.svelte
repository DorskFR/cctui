<script lang="ts">
	import { SegmentedControl, Select, Switch, Textarea } from '@dorsk/tsumikit';
	import DeviceSelect from '#lib/components/molecules/DeviceSelect.svelte';
	import SecondsSlider from '#lib/components/molecules/SecondsSlider.svelte';
	import SpeedSelect from '#lib/components/molecules/SpeedSelect.svelte';
	import VoiceSelect from '#lib/components/molecules/VoiceSelect.svelte';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import {
		BARGE_IN_RANGE,
		type BargeInLevel,
		type MuteCue,
		END_OF_TURN_RANGE,
		REPLY_DELAY_RANGE,
		settings,
		type VoiceLanguage,
		type VoiceSpokenStyle
	} from '#lib/settings.svelte.ts';
	import { canPickSpeaker, micBindsSpeaker } from '#lib/voice/devices.ts';
	import { echo } from '#lib/voice/echo.svelte.ts';
	import { stopWords } from '#lib/voice/stopWords.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { useVoiceConfig } from '#lib/queries/index.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';

	const voiceConfig = useVoiceConfig();
	const caps = $derived(voiceCaps(voiceConfig.data));
	const LANGUAGES: [VoiceLanguage, () => string][] = [
		['auto', m.voice_live_language_auto],
		['en', m.voice_live_language_en],
		['fr', m.voice_live_language_fr]
	];
	const STYLES = [
		{ value: 'brief', label: m.settings_voice_style_brief() },
		{ value: 'normal', label: m.settings_voice_style_normal() },
		{ value: 'verbose', label: m.settings_voice_style_verbose() }
	];
	const PHONE_SPEAKERS = [
		{ value: 'mic', label: m.settings_voice_phone_speaker_auto() },
		{ value: 'media', label: m.settings_voice_phone_speaker_media() }
	];
	const LEVELS = $derived(
		[
			{ value: 'any', label: m.settings_voice_bargein_level_any() },
			{ value: 'normal', label: m.settings_voice_bargein_level_normal() },
			{ value: 'louder', label: m.settings_voice_bargein_level_louder() }
		].map((level) => ({ ...level, disabled: !settings.voice.bargeIn }))
	);
	const CUES = [
		{ value: 'say', label: m.settings_voice_mute_cue_say() },
		{ value: 'sound', label: m.settings_voice_mute_cue_sound() },
		{ value: 'none', label: m.settings_voice_mute_cue_none() }
	];
	const pick = (e: Event) => (e.currentTarget as HTMLSelectElement).value;
	function onStopWords(e: Event) {
		const el = e.currentTarget as HTMLTextAreaElement;
		settings.setVoice({ stopWords: stopWords(el.value) });
		el.value = settings.voice.stopWords.join(', ');
	}
</script>

{#if caps.stt || caps.tts}
	<SettingSection id="voice" icon="🔊" title={m.settings_voice_title()}>
		<SettingGroup>
			{#if caps.tts}
				<SettingRow label={m.settings_voice_autoplay_label()} help={m.settings_voice_autoplay_help()}>
					<Switch
						bind:checked={
							() => settings.voice.autoPlayVoiceNotes,
							(v) => settings.setVoice({ autoPlayVoiceNotes: v })
						}
						label={m.settings_voice_autoplay_label()}
					/>
				</SettingRow>
			{/if}
			{#if caps.stt}
				<SettingRow label={m.settings_voice_mic_label()} help={m.settings_voice_mic_help()}>
					<DeviceSelect kind="mic" reveal />
				</SettingRow>
			{/if}
			{#if caps.tts && canPickSpeaker()}
				<SettingRow label={m.settings_voice_speaker_label()} help={m.settings_voice_speaker_help()}>
					<DeviceSelect kind="speaker" />
				</SettingRow>
			{/if}
			{#if caps.live && micBindsSpeaker()}
				<SettingRow label={m.settings_voice_speaker_label()} help={m.settings_voice_phone_speaker_help()} selfLabelled>
					<SegmentedControl
						options={PHONE_SPEAKERS}
						label={m.settings_voice_speaker_label()}
						bind:value={
							() => (settings.voice.phoneHeadphones ? 'media' : 'mic'),
							(v) => settings.setVoice({ phoneHeadphones: v === 'media' })
						}
					/>
				</SettingRow>
			{/if}
			{#if caps.stt}
				<SettingRow label={m.voice_echo_label()} info={m.voice_echo_help()}>
					<Switch bind:checked={() => echo.wanted, (v) => echo.want(v)} label={m.voice_echo_label()} />
				</SettingRow>
			{/if}
			{#if caps.stt}
				<SettingRow label={m.voice_live_language()} help={m.settings_voice_language_help()}>
					<Select
						value={settings.voice.language}
						style="width:100%"
						aria-label={m.voice_live_language()}
						onchange={(e: Event) => settings.setVoice({ language: pick(e) as VoiceLanguage })}
					>
						{#each LANGUAGES as [value, label] (value)}
							<option {value}>{label()}</option>
						{/each}
					</Select>
				</SettingRow>
			{/if}
			{#if caps.tts}
				<SettingRow label={m.settings_voice_voice_label()} help={m.settings_voice_voice_help()}>
					<VoiceSelect
						config={voiceConfig.data}
						value={settings.voice.voice}
						none={m.settings_voice_voice_default()}
						label={m.settings_voice_voice_label()}
						onpick={(voice) => settings.setVoice({ voice })}
					/>
				</SettingRow>
				{#if voiceConfig.data?.can_summarize}
					<SettingRow label={m.settings_voice_summarize_label()} help={m.settings_voice_summarize_help()}>
						<Switch
							bind:checked={
								() => settings.voice.summarizeLong,
								(v) => settings.setVoice({ summarizeLong: v })
							}
							label={m.settings_voice_summarize_label()}
						/>
					</SettingRow>
				{/if}
				<SettingRow label={m.settings_voice_speed_label()}>
					<SpeedSelect
						value={settings.voice.speed}
						label={m.settings_voice_speed_label()}
						onpick={(speed) => speed && settings.setVoice({ speed })}
					/>
				</SettingRow>
			{/if}
			{#if caps.stt}
				<SettingRow label={m.settings_voice_autosend_label()} help={m.settings_voice_autosend_help()}>
					<Switch
						bind:checked={() => settings.voice.autoSend, (v) => settings.setVoice({ autoSend: v })}
						label={m.settings_voice_autosend_label()}
					/>
				</SettingRow>
				<SettingRow label={m.settings_voice_media_button_label()} help={m.settings_voice_media_button_help()}>
					<Switch
						bind:checked={() => settings.voice.mediaButton, (v) => settings.setVoice({ mediaButton: v })}
						label={m.settings_voice_media_button_label()}
					/>
				</SettingRow>
			{/if}
			{#if caps.live}
				<SettingRow label={m.settings_voice_sent_sound_label()} help={m.settings_voice_sent_sound_help()}>
					<Switch
						bind:checked={() => settings.voice.sentSound, (v) => settings.setVoice({ sentSound: v })}
						label={m.settings_voice_sent_sound_label()}
					/>
				</SettingRow>
				<SettingRow label={m.settings_voice_mute_label()} help={m.settings_voice_mute_help()}>
					<Switch
						bind:checked={() => settings.voice.voiceMute, (v) => settings.setVoice({ voiceMute: v })}
						label={m.settings_voice_mute_label()}
					/>
				</SettingRow>
				<SettingRow label={m.settings_voice_mute_cue_label()} help={m.settings_voice_mute_cue_help()} selfLabelled>
					<SegmentedControl
						options={CUES}
						label={m.settings_voice_mute_cue_label()}
						bind:value={() => settings.voice.muteCue, (v) => settings.setVoice({ muteCue: v as MuteCue })}
					/>
				</SettingRow>
				<SettingRow label={m.settings_voice_bargein_label()} help={m.settings_voice_bargein_help()}>
					<Switch
						bind:checked={() => settings.voice.bargeIn, (v) => settings.setVoice({ bargeIn: v })}
						label={m.settings_voice_bargein_label()}
					/>
				</SettingRow>
				<SettingRow
					label={m.settings_voice_bargein_ms_label()}
					help={m.settings_voice_bargein_ms_help()}
					disabled={!settings.voice.bargeIn}
					selfLabelled
				>
					<SecondsSlider
						value={settings.voice.bargeInMs}
						range={BARGE_IN_RANGE}
						label={m.settings_voice_bargein_ms_label()}
						disabled={!settings.voice.bargeIn}
						onpick={(bargeInMs) => settings.setVoice({ bargeInMs })}
					/>
				</SettingRow>
				<SettingRow
					label={m.settings_voice_bargein_level_label()}
					help={m.settings_voice_bargein_level_help()}
					disabled={!settings.voice.bargeIn}
					selfLabelled
				>
					<SegmentedControl
						options={LEVELS}
						label={m.settings_voice_bargein_level_label()}
						bind:value={
							() => settings.voice.bargeInLevel,
							(v) => settings.setVoice({ bargeInLevel: v as BargeInLevel })
						}
					/>
				</SettingRow>
				<SettingRow label={m.settings_voice_stop_words_label()} help={m.settings_voice_stop_words_help()} wide>
					<Textarea
						block
						autoresize
						rows={1}
						resize="none"
						value={settings.voice.stopWords.join(', ')}
						autocomplete="off"
						onchange={onStopWords}
						aria-label={m.settings_voice_stop_words_label()}
					/>
				</SettingRow>
				<SettingRow
					label={m.settings_voice_reply_delay_label()}
					help={m.settings_voice_reply_delay_help()}
					selfLabelled
				>
					<SecondsSlider
						value={settings.voice.replyDelayMs}
						range={REPLY_DELAY_RANGE}
						label={m.settings_voice_reply_delay_label()}
						onpick={(replyDelayMs) => settings.setVoice({ replyDelayMs })}
					/>
				</SettingRow>
				<SettingRow
					label={m.settings_voice_end_of_turn_label()}
					help={m.settings_voice_end_of_turn_help()}
					selfLabelled
				>
					<SecondsSlider
						value={settings.voice.endOfTurnMs}
						range={END_OF_TURN_RANGE}
						label={m.settings_voice_end_of_turn_label()}
						onpick={(endOfTurnMs) => settings.setVoice({ endOfTurnMs })}
					/>
				</SettingRow>
				<SettingRow label={m.settings_voice_style_label()} help={m.settings_voice_style_help()} selfLabelled>
					<SegmentedControl
						options={STYLES}
						label={m.settings_voice_style_label()}
						bind:value={
							() => settings.voice.spokenStyle,
							(v) => settings.setVoice({ spokenStyle: v as VoiceSpokenStyle })
						}
					/>
				</SettingRow>
			{/if}
		</SettingGroup>
	</SettingSection>
{/if}
