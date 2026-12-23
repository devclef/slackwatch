export const POLL_PRESETS_MINUTES: readonly number[] = [1, 5, 15, 30, 60];
/** Selected when the user sets a new override. */
export const DEFAULT_NEW_INTERVAL_MINUTES = 5;
export const EXPIRY_PRESETS_HOURS: readonly number[] = [1, 4, 12, 24, 72, 168];
/** Selected for a new override, and when changing one that has an expiry. */
export const DEFAULT_EXPIRY_HOURS = 12;

/** `1 min`, `5 min`, `1 h`, `1 h 30 min`, `24 h`. */
export const formatInterval = (minutes: number): string => {
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest === 0 ? `${hours} h` : `${hours} h ${rest} min`;
};

/** `1 h`, `12 h`, `24 h`, `3 days`, `7 days`. */
export const formatHours = (hours: number): string =>
  hours >= 48 && hours % 24 === 0 ? `${hours / 24} days` : `${hours} h`;

/** An RFC 3339 time as `YYYY-MM-DD HH:MM UTC`; the input unchanged when it does not parse. */
export const formatUtc = (iso: string): string => {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const s = date.toISOString();
  return `${s.slice(0, 10)} ${s.slice(11, 16)} UTC`;
};

export type WholeNumberInput = { ok: true; value: number } | { ok: false; error: string };

/** A custom number typed by the user. */
export const parseWholeNumberInput = (
  text: string,
  min: number,
  max: number,
  unit: 'minutes' | 'hours',
): WholeNumberInput => {
  const trimmed = text.trim();
  const value = Number(trimmed);
  if (/^\d+$/.test(trimmed) && value >= min && value <= max) {
    return { ok: true, value };
  }
  return { ok: false, error: `Enter a whole number of ${unit} from ${min} to ${max}` };
};
