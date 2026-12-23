// @vitest-environment jsdom
// The pragma and the jest-dom import let this file also run from the
// worktree root (`npx --prefix frontend vitest run frontend/src/...`),
// where frontend/vite.config.ts is not loaded.
import '@testing-library/jest-dom/vitest';
import React from 'react';
import { render, screen, act, cleanup } from '@testing-library/react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { RefreshAll, REFRESH_POLL_INTERVAL_MS } from '../components/RefreshAll';
import * as apiModule from '../api';
import type { RefreshStatus } from '../types';

vi.mock('react-router-dom', () => ({
  Link: ({ to, children }: { to: string; children: React.ReactNode }) =>
    React.createElement('a', { href: to }, children),
}));

vi.mock('../api', () => ({
  api: {
    getAllWorkloads: vi.fn(),
    updateWorkload: vi.fn(),
    upgradeWorkload: vi.fn(),
    refreshAll: vi.fn(),
    getRefreshStatus: vi.fn(),
    getSettings: vi.fn(),
    getNextScheduleTime: vi.fn(),
  },
}));

const getStatus = apiModule.api.getRefreshStatus as ReturnType<typeof vi.fn>;
const refreshAll = apiModule.api.refreshAll as ReturnType<typeof vi.fn>;

const status = (overrides: Partial<RefreshStatus> = {}): RefreshStatus => ({
  running: false,
  scanned: 0,
  total: 0,
  started_at: null,
  finished_at: null,
  error: null,
  ...overrides,
});

const running = (scanned: number, total: number) =>
  status({ running: true, scanned, total, started_at: '2026-12-23T10:00:00Z' });

const done = (error: string | null = null) =>
  status({
    scanned: 4,
    total: 4,
    started_at: '2026-12-23T10:00:00Z',
    finished_at: '2026-12-23T10:01:00Z',
    error,
  });

/** Lets pending promises settle without moving the clock. */
const flush = async () => {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
};

/** Moves the clock one poll interval and lets the poll settle. */
const nextPoll = async () => {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(REFRESH_POLL_INTERVAL_MS);
  });
};

describe('RefreshAll component', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    getStatus.mockReset();
    refreshAll.mockReset();
    vi.spyOn(console, 'error').mockImplementation(() => {});
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('shows scan progress while the scan runs', async () => {
    getStatus
      .mockResolvedValueOnce(done())
      .mockResolvedValueOnce(running(2, 5))
      .mockResolvedValue(running(2, 5));
    refreshAll.mockResolvedValueOnce(running(0, 5));

    render(<RefreshAll />);
    await flush();
    expect(screen.getByText('Scanned 0 of 5')).toBeInTheDocument();

    await nextPoll();
    expect(screen.getByText('Scanned 2 of 5')).toBeInTheDocument();
    expect(refreshAll).toHaveBeenCalledTimes(1);
  });

  it('shows Refreshed and the Home link when the scan ends cleanly', async () => {
    getStatus.mockResolvedValueOnce(done()).mockResolvedValueOnce(done());
    refreshAll.mockResolvedValueOnce(running(0, 4));

    render(<RefreshAll />);
    await flush();
    await nextPoll();

    expect(screen.getByText('Refreshed')).toBeInTheDocument();
    expect(screen.getByText('Go back to Home')).toBeInTheDocument();
  });

  it('shows the API error and not Refreshed when the scan fails', async () => {
    getStatus
      .mockResolvedValueOnce(done())
      .mockResolvedValueOnce(done('registry unreachable'));
    refreshAll.mockResolvedValueOnce(running(0, 4));

    render(<RefreshAll />);
    await flush();
    await nextPoll();

    expect(screen.getByText('Error: registry unreachable')).toBeInTheDocument();
    expect(screen.queryByText('Refreshed')).not.toBeInTheDocument();
  });

  it('shows the error text when starting the scan fails', async () => {
    getStatus.mockResolvedValueOnce(done());
    refreshAll.mockRejectedValueOnce(new Error('database is locked'));

    render(<RefreshAll />);
    await flush();

    expect(screen.getByText('Error: database is locked')).toBeInTheDocument();
    expect(screen.queryByText('Refreshed')).not.toBeInTheDocument();
  });

  it('joins a running scan without starting a new one', async () => {
    getStatus.mockResolvedValueOnce(running(3, 9)).mockResolvedValueOnce(done());

    render(<RefreshAll />);
    await flush();
    expect(screen.getByText('Scanned 3 of 9')).toBeInTheDocument();

    await nextPoll();
    expect(screen.getByText('Refreshed')).toBeInTheDocument();
    expect(refreshAll).not.toHaveBeenCalled();
  });

  it('keeps polling after one failed poll and still ends Refreshed', async () => {
    getStatus
      .mockResolvedValueOnce(done())
      .mockRejectedValueOnce(new Error('Network Error'))
      .mockResolvedValueOnce(done());
    refreshAll.mockResolvedValueOnce(running(1, 4));

    render(<RefreshAll />);
    await flush();
    await nextPoll();
    expect(screen.getByText('Scanned 1 of 4')).toBeInTheDocument();
    expect(
      screen.queryByText('Lost contact with the server, still retrying...')
    ).not.toBeInTheDocument();

    await nextPoll();
    expect(screen.getByText('Refreshed')).toBeInTheDocument();
  });

  it('shows the retry note after three failed polls in a row and keeps polling', async () => {
    getStatus
      .mockResolvedValueOnce(done())
      .mockRejectedValueOnce(new Error('Network Error'))
      .mockRejectedValueOnce(new Error('Network Error'))
      .mockRejectedValueOnce(new Error('Network Error'))
      .mockResolvedValueOnce(running(3, 4))
      .mockResolvedValueOnce(done());
    refreshAll.mockResolvedValueOnce(running(1, 4));

    render(<RefreshAll />);
    await flush();
    await nextPoll();
    await nextPoll();
    expect(
      screen.queryByText('Lost contact with the server, still retrying...')
    ).not.toBeInTheDocument();

    await nextPoll();
    expect(
      screen.getByText('Lost contact with the server, still retrying...')
    ).toBeInTheDocument();
    expect(screen.getByText('Scanned 1 of 4')).toBeInTheDocument();

    await nextPoll();
    expect(screen.getByText('Scanned 3 of 4')).toBeInTheDocument();
    expect(
      screen.queryByText('Lost contact with the server, still retrying...')
    ).not.toBeInTheDocument();

    await nextPoll();
    expect(screen.getByText('Refreshed')).toBeInTheDocument();
  });

  it('stops polling once the scan ends', async () => {
    getStatus.mockResolvedValueOnce(running(1, 2)).mockResolvedValue(done());

    render(<RefreshAll />);
    await flush();
    await nextPoll();
    expect(screen.getByText('Refreshed')).toBeInTheDocument();
    const calls = getStatus.mock.calls.length;

    await nextPoll();
    await nextPoll();
    expect(getStatus).toHaveBeenCalledTimes(calls);
  });

  it('stops polling after unmount', async () => {
    getStatus.mockResolvedValue(running(1, 10));

    const { unmount } = render(<RefreshAll />);
    await flush();
    await nextPoll();
    const calls = getStatus.mock.calls.length;
    expect(calls).toBe(2);

    unmount();
    await nextPoll();
    await nextPoll();
    expect(getStatus).toHaveBeenCalledTimes(calls);
    expect(vi.getTimerCount()).toBe(0);
  });
});
