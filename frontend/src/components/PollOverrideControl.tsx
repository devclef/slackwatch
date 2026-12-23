import React, { useState } from 'react';
import { api } from '../api';
import { PollOverride, PollOverrides } from '../types';
import {
  DEFAULT_EXPIRY_HOURS,
  DEFAULT_NEW_INTERVAL_MINUTES,
  EXPIRY_PRESETS_HOURS,
  POLL_PRESETS_MINUTES,
  formatHours,
  formatInterval,
  formatUtc,
  parseWholeNumberInput,
} from '../pollInterval';

export interface PollOverrideControlProps {
  namespace: string;
  name: string;
  /** The workload's override, or null for the default schedule. */
  override: PollOverride | null;
  /** The response of GET /api/poll-overrides, for the switch and the ranges. */
  limits: Omit<PollOverrides, 'overrides'>;
  /** Called after a successful save or removal, to reload the overrides. */
  onChange: () => void;
}

const errorText = (err: unknown): string =>
  err instanceof Error ? err.message : String(err);

export const PollOverrideControl: React.FC<PollOverrideControlProps> = ({
  namespace,
  name,
  override,
  limits,
  onChange,
}) => {
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [intervalChoice, setIntervalChoice] = useState('');
  const [customMinutes, setCustomMinutes] = useState('');
  const [expiryChoice, setExpiryChoice] = useState('');
  const [customHours, setCustomHours] = useState('');

  const startEditing = () => {
    if (override === null) {
      setIntervalChoice(String(DEFAULT_NEW_INTERVAL_MINUTES));
      setCustomMinutes('');
      setExpiryChoice(String(DEFAULT_EXPIRY_HOURS));
    } else {
      const minutes = override.interval_minutes;
      if (POLL_PRESETS_MINUTES.includes(minutes)) {
        setIntervalChoice(String(minutes));
        setCustomMinutes('');
      } else {
        setIntervalChoice('custom');
        setCustomMinutes(String(minutes));
      }
      setExpiryChoice(override.expires_at === null ? 'never' : String(DEFAULT_EXPIRY_HOURS));
    }
    setCustomHours('');
    setError(null);
    setEditing(true);
  };

  const cancel = () => {
    setEditing(false);
    setError(null);
  };

  const save = async () => {
    let minutes: number;
    if (intervalChoice === 'custom') {
      const parsed = parseWholeNumberInput(
        customMinutes, limits.min_minutes, limits.max_minutes, 'minutes',
      );
      if (!parsed.ok) {
        setError(parsed.error);
        return;
      }
      minutes = parsed.value;
    } else {
      minutes = Number(intervalChoice);
    }

    let hours: number | null;
    if (expiryChoice === 'never') {
      hours = null;
    } else if (expiryChoice === 'custom') {
      const parsed = parseWholeNumberInput(
        customHours, limits.min_expiry_hours, limits.max_expiry_hours, 'hours',
      );
      if (!parsed.ok) {
        setError(parsed.error);
        return;
      }
      hours = parsed.value;
    } else {
      hours = Number(expiryChoice);
    }

    setBusy(true);
    setError(null);
    try {
      await api.setPollOverride(namespace, name, minutes, hours);
      setEditing(false);
      onChange();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.removePollOverride(namespace, name);
      onChange();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const errorBox = error !== null && (
    <div className="poll-override-error" role="alert">{error}</div>
  );

  if (editing) {
    return (
      <div className="poll-override">
        <select
          aria-label="Polling interval"
          value={intervalChoice}
          onChange={(e) => setIntervalChoice(e.target.value)}
          disabled={busy}
        >
          {POLL_PRESETS_MINUTES.map((n) => (
            <option key={n} value={String(n)}>Every {formatInterval(n)}</option>
          ))}
          <option value="custom">Custom</option>
        </select>
        {intervalChoice === 'custom' && (
          <input
            type="number"
            aria-label="Interval in minutes"
            min={limits.min_minutes}
            max={limits.max_minutes}
            step={1}
            value={customMinutes}
            onChange={(e) => setCustomMinutes(e.target.value)}
            disabled={busy}
          />
        )}
        <select
          aria-label="Return to default schedule after"
          value={expiryChoice}
          onChange={(e) => setExpiryChoice(e.target.value)}
          disabled={busy}
        >
          {EXPIRY_PRESETS_HOURS.map((h) => (
            <option key={h} value={String(h)}>{formatHours(h)}</option>
          ))}
          <option value="never">Never</option>
          <option value="custom">Custom</option>
        </select>
        {expiryChoice === 'custom' && (
          <input
            type="number"
            aria-label="Hours until default schedule"
            min={limits.min_expiry_hours}
            max={limits.max_expiry_hours}
            step={1}
            value={customHours}
            onChange={(e) => setCustomHours(e.target.value)}
            disabled={busy}
          />
        )}
        <span className="poll-override-hint">The time counts from when you save.</span>
        <button type="button" className="poll-override-save" onClick={save} disabled={busy}>
          Save
        </button>
        <button type="button" className="poll-override-cancel" onClick={cancel} disabled={busy}>
          Cancel
        </button>
        {errorBox}
      </div>
    );
  }

  if (override === null) {
    return (
      <div className="poll-override">
        <span className="poll-override-default">Polling: default schedule</span>
        {limits.enabled && (
          <button type="button" className="poll-override-edit" onClick={startEditing} disabled={busy}>
            Poll more often
          </button>
        )}
        {errorBox}
      </div>
    );
  }

  return (
    <div className="poll-override">
      <span className="poll-override-active">
        Polling every {formatInterval(override.interval_minutes)}
      </span>
      <span className="poll-override-expiry">
        {override.expires_at === null ? 'No expiry' : `Until ${formatUtc(override.expires_at)}`}
      </span>
      {override.last_polled_at !== null && (
        <span className="poll-override-last">Last polled {formatUtc(override.last_polled_at)}</span>
      )}
      {!limits.enabled && (
        <span className="poll-override-paused">
          Paused: per-workload polling is disabled in the config
        </span>
      )}
      {override.last_error !== null && (
        <div className="poll-override-last-error">Last poll failed: {override.last_error}</div>
      )}
      {limits.enabled && (
        <button type="button" className="poll-override-edit" onClick={startEditing} disabled={busy}>
          Change
        </button>
      )}
      <button type="button" className="poll-override-remove" onClick={remove} disabled={busy}>
        Use default schedule
      </button>
      {errorBox}
    </div>
  );
};
