import type { EventRetentionInfo } from '@bindings/EventRetentionInfo';
import type { HarnessAutoupdateInfo } from '@bindings/HarnessAutoupdateInfo';
import type { RoomLimitInfo } from '@bindings/RoomLimitInfo';
import type { SpawnDefaultsInfo } from '@bindings/SpawnDefaultsInfo';
import type { SpeechSettingsInfo } from '@bindings/SpeechSettingsInfo';
import type { UploadCapsInfo } from '@bindings/UploadCapsInfo';
import type { UpstreamHostsInfo } from '@bindings/UpstreamHostsInfo';

const isRecord = (v: unknown): v is Record<string, unknown> =>
	typeof v === 'object' && v !== null && !Array.isArray(v);

export function asSpawnDefaultsInfo(v: unknown): SpawnDefaultsInfo | null {
	if (!isRecord(v)) return null;
	const parts = [v.effective, v.sources, v.settings, v.env, v.defaults];
	return parts.every(isRecord) ? (v as SpawnDefaultsInfo) : null;
}

export function asSpeechSettingsInfo(v: unknown): SpeechSettingsInfo | null {
	if (!isRecord(v) || !isRecord(v.config)) return null;
	if (typeof v.config.enabled !== 'boolean' || typeof v.has_key !== 'boolean') return null;
	return v as SpeechSettingsInfo;
}

export function asUpstreamHostsInfo(v: unknown): UpstreamHostsInfo | null {
	if (!isRecord(v)) return null;
	return [v.hosts, v.env, v.managed].every(Array.isArray) ? (v as UpstreamHostsInfo) : null;
}

export function asHarnessAutoupdateInfo(v: unknown): HarnessAutoupdateInfo | null {
	if (!isRecord(v) || !Array.isArray(v.machines)) return null;
	return v.instance === null || isRecord(v.instance) ? (v as HarnessAutoupdateInfo) : null;
}

export function asUploadCapsInfo(v: unknown): UploadCapsInfo | null {
	return isRecord(v) && isRecord(v.effective) && isRecord(v.defaults) ? (v as UploadCapsInfo) : null;
}

export function asEventRetentionInfo(v: unknown): EventRetentionInfo | null {
	return isRecord(v) && typeof v.days === 'number' ? (v as EventRetentionInfo) : null;
}

export function asRoomLimitInfo(v: unknown): RoomLimitInfo | null {
	return isRecord(v) && typeof v.max_members === 'number' && typeof v.ceiling === 'number'
		? (v as RoomLimitInfo)
		: null;
}
