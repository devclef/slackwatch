// @vitest-environment jsdom
// The pragma and the jest-dom import let this file also run from the
// worktree root (`npx --prefix frontend vitest run frontend/src/...`),
// where frontend/vite.config.ts is not loaded.
import '@testing-library/jest-dom/vitest';
import { render, screen, fireEvent, waitFor, cleanup } from '@testing-library/react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { PollOverrideControl } from '../components/PollOverrideControl';
import { api } from '../api';
import { PollOverride, PollOverrides } from '../types';

vi.mock('../api', () => ({
  api: {
    getPollOverrides: vi.fn(),
    setPollOverride: vi.fn(),
    removePollOverride: vi.fn(),
  },
}));

const setPollOverride = vi.mocked(api.setPollOverride);
const removePollOverride = vi.mocked(api.removePollOverride);

const makeLimits = (enabled = true): Omit<PollOverrides, 'overrides'> => ({
  enabled,
  min_minutes: 1,
  max_minutes: 1440,
  default_expiry_hours: 12,
  min_expiry_hours: 1,
  max_expiry_hours: 720,
});

const makeOverride = (fields: Partial<PollOverride> = {}): PollOverride => ({
  name: 'app-b',
  namespace: 'ns-a',
  interval_minutes: 15,
  expires_at: '2026-01-01T10:42:59+00:00',
  created_at: '2026-01-01T08:00:00+00:00',
  updated_at: '2026-01-01T08:00:00+00:00',
  last_polled_at: null,
  last_error: null,
  ...fields,
});

const renderControl = (
  override: PollOverride | null,
  limits = makeLimits(),
  onChange = vi.fn(),
) => {
  render(
    <PollOverrideControl
      namespace="ns-a"
      name="app-b"
      override={override}
      limits={limits}
      onChange={onChange}
    />,
  );
  return onChange;
};

const intervalSelect = () => screen.getByLabelText('Polling interval') as HTMLSelectElement;
const expirySelect = () =>
  screen.getByLabelText('Return to default schedule after') as HTMLSelectElement;

describe('PollOverrideControl', () => {
  beforeEach(() => {
    vi.resetAllMocks();
  });

  afterEach(() => {
    cleanup();
  });

  it('shows the default schedule and a button to poll more often', () => {
    renderControl(null);
    expect(screen.getByText('Polling: default schedule')).toHaveClass('poll-override-default');
    expect(screen.getByRole('button', { name: 'Poll more often' })).toHaveClass('poll-override-edit');
  });

  it('offers no button when polling is disabled', () => {
    renderControl(null, makeLimits(false));
    expect(screen.getByText('Polling: default schedule')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it('shows the interval, expiry, last poll and last error of an override', () => {
    renderControl(
      makeOverride({
        interval_minutes: 90,
        expires_at: '2026-01-01T12:42:59+02:00',
        last_polled_at: '2026-01-01T09:30:10Z',
        last_error: 'registry timed out',
      }),
    );
    expect(screen.getByText('Polling every 1 h 30 min')).toHaveClass('poll-override-active');
    expect(screen.getByText('Until 2026-01-01 10:42 UTC')).toHaveClass('poll-override-expiry');
    expect(screen.getByText('Last polled 2026-01-01 09:30 UTC')).toHaveClass('poll-override-last');
    expect(screen.getByText('Last poll failed: registry timed out')).toHaveClass(
      'poll-override-last-error',
    );
    expect(screen.getByRole('button', { name: 'Change' })).toHaveClass('poll-override-edit');
    expect(screen.getByRole('button', { name: 'Use default schedule' })).toHaveClass(
      'poll-override-remove',
    );
    expect(screen.queryByText(/Paused/)).not.toBeInTheDocument();
  });

  it('shows No expiry for an override without one', () => {
    renderControl(makeOverride({ interval_minutes: 5, expires_at: null }));
    expect(screen.getByText('Polling every 5 min')).toBeInTheDocument();
    expect(screen.getByText('No expiry')).toHaveClass('poll-override-expiry');
    expect(screen.queryByText(/Until/)).not.toBeInTheDocument();
    expect(screen.queryByText(/Last polled/)).not.toBeInTheDocument();
  });

  it('marks an override paused when polling is disabled', () => {
    renderControl(makeOverride({ interval_minutes: 30 }), makeLimits(false));
    expect(
      screen.getByText('Paused: per-workload polling is disabled in the config'),
    ).toHaveClass('poll-override-paused');
    expect(screen.queryByRole('button', { name: 'Change' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Poll more often' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Use default schedule' })).toBeInTheDocument();
  });

  it('starts a new override on 5 min and 12 h', () => {
    renderControl(null);
    fireEvent.click(screen.getByRole('button', { name: 'Poll more often' }));
    expect(intervalSelect().value).toBe('5');
    expect(intervalSelect().selectedOptions[0]).toHaveTextContent('Every 5 min');
    expect(expirySelect().value).toBe('12');
    expect(expirySelect().selectedOptions[0]).toHaveTextContent('12 h');
    expect(screen.getByText('The time counts from when you save.')).toHaveClass(
      'poll-override-hint',
    );
    expect(screen.queryByLabelText('Interval in minutes')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Hours until default schedule')).not.toBeInTheDocument();
  });

  it('saves a preset interval and expiry and calls onChange', async () => {
    setPollOverride.mockResolvedValue(makeOverride({ interval_minutes: 15 }));
    const onChange = renderControl(null);
    fireEvent.click(screen.getByRole('button', { name: 'Poll more often' }));
    fireEvent.change(intervalSelect(), { target: { value: '15' } });
    fireEvent.change(expirySelect(), { target: { value: '72' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(onChange).toHaveBeenCalledTimes(1));
    expect(setPollOverride).toHaveBeenCalledWith('ns-a', 'app-b', 15, 72);
    expect(screen.queryByLabelText('Polling interval')).not.toBeInTheDocument();
  });

  it('saves no expiry when Never is chosen', async () => {
    setPollOverride.mockResolvedValue(makeOverride({ interval_minutes: 1, expires_at: null }));
    const onChange = renderControl(null);
    fireEvent.click(screen.getByRole('button', { name: 'Poll more often' }));
    fireEvent.change(intervalSelect(), { target: { value: '1' } });
    fireEvent.change(expirySelect(), { target: { value: 'never' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(onChange).toHaveBeenCalledTimes(1));
    expect(setPollOverride).toHaveBeenCalledWith('ns-a', 'app-b', 1, null);
  });

  it('saves a custom interval and a custom expiry', async () => {
    setPollOverride.mockResolvedValue(makeOverride({ interval_minutes: 7 }));
    const onChange = renderControl(null);
    fireEvent.click(screen.getByRole('button', { name: 'Poll more often' }));
    fireEvent.change(intervalSelect(), { target: { value: 'custom' } });
    fireEvent.change(screen.getByLabelText('Interval in minutes'), { target: { value: '7' } });
    fireEvent.change(expirySelect(), { target: { value: 'custom' } });
    fireEvent.change(screen.getByLabelText('Hours until default schedule'), {
      target: { value: '36' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(onChange).toHaveBeenCalledTimes(1));
    expect(setPollOverride).toHaveBeenCalledWith('ns-a', 'app-b', 7, 36);
  });

  it('rejects an invalid custom value without calling the API', () => {
    const onChange = renderControl(null);
    fireEvent.click(screen.getByRole('button', { name: 'Poll more often' }));
    fireEvent.change(intervalSelect(), { target: { value: 'custom' } });
    fireEvent.change(screen.getByLabelText('Interval in minutes'), { target: { value: '5000' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    const alert = screen.getByRole('alert');
    expect(alert).toHaveClass('poll-override-error');
    expect(alert).toHaveTextContent('Enter a whole number of minutes from 1 to 1440');

    fireEvent.change(screen.getByLabelText('Interval in minutes'), { target: { value: '10' } });
    fireEvent.change(expirySelect(), { target: { value: 'custom' } });
    fireEvent.change(screen.getByLabelText('Hours until default schedule'), {
      target: { value: '0' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Enter a whole number of hours from 1 to 720',
    );
    expect(setPollOverride).not.toHaveBeenCalled();
    expect(onChange).not.toHaveBeenCalled();
    expect(intervalSelect()).toBeInTheDocument();
  });

  it('shows the API error when saving fails', async () => {
    setPollOverride.mockRejectedValue(new Error('workload has not been scanned'));
    const onChange = renderControl(null);
    fireEvent.click(screen.getByRole('button', { name: 'Poll more often' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('workload has not been scanned');
    expect(setPollOverride).toHaveBeenCalledWith('ns-a', 'app-b', 5, 12);
    expect(onChange).not.toHaveBeenCalled();
    expect(intervalSelect()).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save' })).not.toBeDisabled();
  });

  it('opens the editor on the current interval and Never when it has no expiry', () => {
    renderControl(makeOverride({ interval_minutes: 30, expires_at: null }));
    fireEvent.click(screen.getByRole('button', { name: 'Change' }));
    expect(intervalSelect().value).toBe('30');
    expect(expirySelect().value).toBe('never');
    cleanup();

    renderControl(makeOverride({ interval_minutes: 45, expires_at: '2026-01-02T00:00:00Z' }));
    fireEvent.click(screen.getByRole('button', { name: 'Change' }));
    expect(intervalSelect().value).toBe('custom');
    expect(screen.getByLabelText('Interval in minutes')).toHaveValue(45);
    expect(expirySelect().value).toBe('12');
  });

  it('cancel leaves edit mode without saving', () => {
    const onChange = renderControl(null);
    fireEvent.click(screen.getByRole('button', { name: 'Poll more often' }));
    fireEvent.change(intervalSelect(), { target: { value: 'custom' } });
    fireEvent.change(screen.getByLabelText('Interval in minutes'), { target: { value: 'abc' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(screen.getByRole('alert')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByLabelText('Polling interval')).not.toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.getByText('Polling: default schedule')).toBeInTheDocument();
    expect(setPollOverride).not.toHaveBeenCalled();
    expect(removePollOverride).not.toHaveBeenCalled();
    expect(onChange).not.toHaveBeenCalled();
  });

  it('removes the override and calls onChange', async () => {
    removePollOverride.mockResolvedValue(undefined);
    const onChange = renderControl(makeOverride({ interval_minutes: 60 }));
    fireEvent.click(screen.getByRole('button', { name: 'Use default schedule' }));
    await waitFor(() => expect(onChange).toHaveBeenCalledTimes(1));
    expect(removePollOverride).toHaveBeenCalledWith('ns-a', 'app-b');
    expect(setPollOverride).not.toHaveBeenCalled();
  });
});
