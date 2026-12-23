import { describe, it, expect } from 'vitest';
import { formatHours, formatInterval, formatUtc, parseWholeNumberInput } from '../pollInterval';

describe('pollInterval helpers', () => {
  it('formats intervals in minutes and hours', () => {
    expect(formatInterval(1)).toBe('1 min');
    expect(formatInterval(5)).toBe('5 min');
    expect(formatInterval(60)).toBe('1 h');
    expect(formatInterval(90)).toBe('1 h 30 min');
    expect(formatInterval(1440)).toBe('24 h');
  });

  it('formats expiry hours and days', () => {
    expect(formatHours(1)).toBe('1 h');
    expect(formatHours(12)).toBe('12 h');
    expect(formatHours(24)).toBe('24 h');
    expect(formatHours(72)).toBe('3 days');
    expect(formatHours(168)).toBe('7 days');
  });

  it('formats a time in UTC', () => {
    expect(formatUtc('2026-01-01T10:42:59.123+00:00')).toBe('2026-01-01 10:42 UTC');
    expect(formatUtc('2026-01-01T12:42:59+02:00')).toBe('2026-01-01 10:42 UTC');
  });

  it('returns an unparseable time unchanged', () => {
    expect(formatUtc('not a time')).toBe('not a time');
  });

  it('accepts a whole number in range', () => {
    expect(parseWholeNumberInput('15', 1, 1440, 'minutes')).toEqual({ ok: true, value: 15 });
    expect(parseWholeNumberInput('  30 ', 1, 1440, 'minutes')).toEqual({ ok: true, value: 30 });
    expect(parseWholeNumberInput('1', 1, 1440, 'minutes')).toEqual({ ok: true, value: 1 });
    expect(parseWholeNumberInput('1440', 1, 1440, 'minutes')).toEqual({ ok: true, value: 1440 });
    expect(parseWholeNumberInput('168', 1, 168, 'hours')).toEqual({ ok: true, value: 168 });
  });

  it('rejects empty, fractional, negative and out-of-range input with the unit', () => {
    const minutesError = { ok: false, error: 'Enter a whole number of minutes from 1 to 1440' };
    expect(parseWholeNumberInput('', 1, 1440, 'minutes')).toEqual(minutesError);
    expect(parseWholeNumberInput('   ', 1, 1440, 'minutes')).toEqual(minutesError);
    expect(parseWholeNumberInput('1.5', 1, 1440, 'minutes')).toEqual(minutesError);
    expect(parseWholeNumberInput('-5', 1, 1440, 'minutes')).toEqual(minutesError);
    expect(parseWholeNumberInput('0', 1, 1440, 'minutes')).toEqual(minutesError);
    expect(parseWholeNumberInput('1441', 1, 1440, 'minutes')).toEqual(minutesError);

    const hoursError = { ok: false, error: 'Enter a whole number of hours from 1 to 168' };
    expect(parseWholeNumberInput('169', 1, 168, 'hours')).toEqual(hoursError);
    expect(parseWholeNumberInput('2.5', 1, 168, 'hours')).toEqual(hoursError);
  });
});
