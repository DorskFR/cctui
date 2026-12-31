/** The `auto_limit_reset` policy stored on a provider's `provider_settings`.
 *  Mirrors the server's reading: anything absent or malformed falls back to a
 *  default, and the default is off. */
export type AutoLimitReset = {
	enabled: boolean;
	/** A reset that refills the week waits until this much of it is used. */
	week_used_pct: number;
	/** ...and is kept when the week starts anew sooner than this many days. */
	week_days_left: number;
};

export const AUTO_LIMIT_RESET_KEY = 'auto_limit_reset';

export const AUTO_LIMIT_RESET_DEFAULT: AutoLimitReset = {
	enabled: false,
	week_used_pct: 95,
	week_days_left: 1
};

const num = (v: unknown, fallback: number): number => {
	const n = Number(v);
	return v !== null && v !== undefined && v !== '' && Number.isFinite(n) && n >= 0 ? n : fallback;
};

export function readAutoLimitReset(settings: Record<string, unknown> | null | undefined): AutoLimitReset {
	const raw = settings?.[AUTO_LIMIT_RESET_KEY];
	if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return { ...AUTO_LIMIT_RESET_DEFAULT };
	const r = raw as Record<string, unknown>;
	return {
		enabled: r.enabled === true,
		week_used_pct: num(r.week_used_pct, AUTO_LIMIT_RESET_DEFAULT.week_used_pct),
		week_days_left: num(r.week_days_left, AUTO_LIMIT_RESET_DEFAULT.week_days_left)
	};
}

/** `provider_settings` with the policy written in. Off with every knob at its
 *  default drops the key, so an untouched provider row stays as it was. */
export function writeAutoLimitReset(
	settings: Record<string, unknown>,
	policy: AutoLimitReset
): Record<string, unknown> {
	const { [AUTO_LIMIT_RESET_KEY]: _, ...rest } = settings;
	const clean: AutoLimitReset = {
		enabled: policy.enabled,
		week_used_pct: num(policy.week_used_pct, AUTO_LIMIT_RESET_DEFAULT.week_used_pct),
		week_days_left: num(policy.week_days_left, AUTO_LIMIT_RESET_DEFAULT.week_days_left)
	};
	const isDefault = (Object.keys(clean) as (keyof AutoLimitReset)[]).every(
		(k) => clean[k] === AUTO_LIMIT_RESET_DEFAULT[k]
	);
	return isDefault ? rest : { ...rest, [AUTO_LIMIT_RESET_KEY]: clean };
}
