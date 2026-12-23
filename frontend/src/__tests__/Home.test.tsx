// @vitest-environment jsdom
// The pragma and the jest-dom import let this file also run from the
// worktree root (`npx --prefix frontend vitest run frontend/src/...`),
// where frontend/vite.config.ts is not loaded.
import '@testing-library/jest-dom/vitest';
import React from 'react';
import axios from 'axios';
import { render, screen, waitFor, act, cleanup } from '@testing-library/react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { Home, HOME_SCAN_POLL_INTERVAL_MS } from '../components/Home';
import * as apiModule from '../api';

// Mock react-router-dom's Link to avoid router context requirements
vi.mock('react-router-dom', () => ({
  Link: ({ to, children }: { to: string; children: React.ReactNode }) =>
    React.createElement('a', { href: to }, children),
}));

// Mock the api module
vi.mock('../api', () => ({
  api: {
    getAllWorkloads: vi.fn(),
    updateWorkload: vi.fn(),
    upgradeWorkload: vi.fn(),
    refreshAll: vi.fn(),
    getRefreshStatus: vi.fn(),
    getSettings: vi.fn(),
    getNextScheduleTime: vi.fn(),
    getPollOverrides: vi.fn(),
  },
}));

// Stub out console.error to keep test output clean
const originalConsoleError = console.error;

const scanStatus = (running: boolean, scanned = 0, total = 0) => ({
  running,
  scanned,
  total,
  started_at: running ? '2026-12-23T10:00:00Z' : null,
  finished_at: running ? null : '2026-12-23T10:05:00Z',
  error: null,
});

const fakeWorkload = (name: string) => ({
  name,
  namespace: 'default',
  image: 'nginx',
  current_version: '1.0.0',
  latest_version: '1.0.0',
  last_scanned: '2026-12-23',
  update_available: 'NotAvailable',
  scan_exhausted: 'false',
});

const mockedApi = apiModule.api as unknown as Record<string, ReturnType<typeof vi.fn>>;

describe('Home component', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    console.error = originalConsoleError;
    mockedApi.getRefreshStatus.mockResolvedValue(scanStatus(false));
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    console.error = originalConsoleError;
  });

  it('shows loading state initially', () => {
    // Don't resolve the promise — component should show loading
    (apiModule.api.getAllWorkloads as ReturnType<typeof vi.fn>).mockReturnValue(
      new Promise(() => {})
    );
    render(<Home />);
    expect(screen.getByText('Loading workloads...')).toBeInTheDocument();
  });

  it('renders workloads after successful fetch', async () => {
    (apiModule.api.getAllWorkloads as ReturnType<typeof vi.fn>).mockResolvedValue([
      {
        name: 'test-app',
        namespace: 'default',
        image: 'nginx',
        current_version: '1.0.0',
        latest_version: '1.0.0',
        last_scanned: '2026-07-28',
        update_available: 'NotAvailable',
        scan_exhausted: 'false',
      },
    ]);

    render(<Home />);

    await waitFor(() => {
      expect(screen.getByText('test-app')).toBeInTheDocument();
    });

    expect(screen.queryByText('Loading workloads...')).not.toBeInTheDocument();
  });

  it('shows the auto-upgrade policy badge only when set', async () => {
    (apiModule.api.getAllWorkloads as ReturnType<typeof vi.fn>).mockResolvedValue([
      {
        name: 'auto-app',
        namespace: 'default',
        image: 'nginx',
        current_version: '1.0.0',
        latest_version: '1.0.0',
        last_scanned: '2026-10-25',
        update_available: 'NotAvailable',
        scan_exhausted: 'false',
        auto_upgrade: 'minor',
      },
      {
        name: 'manual-app',
        namespace: 'default',
        image: 'nginx',
        current_version: '1.0.0',
        latest_version: '1.0.0',
        last_scanned: '2026-10-25',
        update_available: 'NotAvailable',
        scan_exhausted: 'false',
        auto_upgrade: null,
      },
    ]);

    render(<Home />);

    await waitFor(() => {
      expect(screen.getByText('auto-app')).toBeInTheDocument();
    });

    expect(screen.getAllByText(/Auto-upgrade:/)).toHaveLength(1);
    expect(screen.getByText('Auto-upgrade: minor')).toBeInTheDocument();
  });

  it('renders empty state when no workloads are found', async () => {
    (apiModule.api.getAllWorkloads as ReturnType<typeof vi.fn>).mockResolvedValue([]);

    render(<Home />);

    await waitFor(() => {
      expect(screen.getByText('No workloads found')).toBeInTheDocument();
    });

    expect(screen.getByText('Click to Refresh All')).toBeInTheDocument();
  });

  it('renders error state when fetch fails', async () => {
    (apiModule.api.getAllWorkloads as ReturnType<typeof vi.fn>).mockRejectedValue(
      new Error('network error')
    );

    // Suppress the console.error from the component's catch block
    console.error = vi.fn();

    render(<Home />);

    await waitFor(() => {
      expect(screen.getByText('Error: network error')).toBeInTheDocument();
    });
  });

  it('shows the error text the API sent in an {error} body', async () => {
    // Run the real getAllWorkloads so the {error} body goes through api.ts.
    const actual = await vi.importActual<typeof import('../api')>('../api');
    const getSpy = vi
      .spyOn(axios, 'get')
      .mockResolvedValue({ data: { error: 'database is locked' } });
    mockedApi.getAllWorkloads.mockImplementation(actual.api.getAllWorkloads);
    console.error = vi.fn();

    try {
      render(<Home />);

      await waitFor(() => {
        expect(screen.getByText('Error: database is locked')).toBeInTheDocument();
      });
      expect(getSpy).toHaveBeenCalledWith('/api/workloads');
      expect(screen.queryByText(/Failed to fetch workloads/)).not.toBeInTheDocument();
    } finally {
      getSpy.mockRestore();
    }
  });

  it('shows no banner when no scan is running', async () => {
    mockedApi.getAllWorkloads.mockResolvedValue([fakeWorkload('idle-app')]);

    render(<Home />);

    await waitFor(() => {
      expect(screen.getByText('idle-app')).toBeInTheDocument();
    });
    expect(mockedApi.getRefreshStatus).toHaveBeenCalledTimes(1);
    expect(screen.queryByText(/Scan in progress/)).not.toBeInTheDocument();
  });

  it('shows a progress banner while a scan is running', async () => {
    mockedApi.getAllWorkloads.mockResolvedValue([fakeWorkload('partial-app')]);
    mockedApi.getRefreshStatus.mockResolvedValue(scanStatus(true, 12, 39));

    render(<Home />);

    await waitFor(() => {
      expect(
        screen.getByText('Scan in progress: scanned 12 of 39, list may be incomplete')
      ).toBeInTheDocument();
    });
    expect(screen.getByText('partial-app')).toBeInTheDocument();
  });

  it('polls while running, then hides the banner and reloads the list', async () => {
    vi.useFakeTimers();
    mockedApi.getAllWorkloads
      .mockResolvedValueOnce([fakeWorkload('first-app')])
      .mockResolvedValue([fakeWorkload('first-app'), fakeWorkload('second-app')]);
    mockedApi.getRefreshStatus
      .mockResolvedValueOnce(scanStatus(true, 1, 2))
      .mockResolvedValueOnce(scanStatus(true, 2, 2))
      .mockResolvedValue(scanStatus(false, 2, 2));

    render(<Home />);
    await act(async () => {});

    expect(screen.getByText('first-app')).toBeInTheDocument();
    expect(screen.getByText(/scanned 1 of 2/)).toBeInTheDocument();
    expect(mockedApi.getAllWorkloads).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(HOME_SCAN_POLL_INTERVAL_MS);
    });
    expect(screen.getByText(/scanned 2 of 2/)).toBeInTheDocument();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(HOME_SCAN_POLL_INTERVAL_MS);
    });

    expect(screen.queryByText(/Scan in progress/)).not.toBeInTheDocument();
    expect(mockedApi.getAllWorkloads).toHaveBeenCalledTimes(2);
    expect(screen.getByText('second-app')).toBeInTheDocument();
    expect(mockedApi.getRefreshStatus).toHaveBeenCalledTimes(3);

    // Polling has stopped.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(HOME_SCAN_POLL_INTERVAL_MS * 3);
    });
    expect(mockedApi.getRefreshStatus).toHaveBeenCalledTimes(3);
  });

  it('keeps the page working when a status poll fails', async () => {
    vi.useFakeTimers();
    console.error = vi.fn();
    mockedApi.getAllWorkloads.mockResolvedValue([fakeWorkload('steady-app')]);
    mockedApi.getRefreshStatus
      .mockResolvedValueOnce(scanStatus(true, 3, 10))
      .mockRejectedValueOnce(new Error('timeout'))
      .mockResolvedValue(scanStatus(true, 5, 10));

    render(<Home />);
    await act(async () => {});
    expect(screen.getByText(/scanned 3 of 10/)).toBeInTheDocument();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(HOME_SCAN_POLL_INTERVAL_MS);
    });
    expect(screen.getByText('steady-app')).toBeInTheDocument();
    expect(screen.getByText(/scanned 3 of 10/)).toBeInTheDocument();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(HOME_SCAN_POLL_INTERVAL_MS);
    });
    expect(screen.getByText(/scanned 5 of 10/)).toBeInTheDocument();
  });

  it('keeps the page working when the first status check fails', async () => {
    console.error = vi.fn();
    mockedApi.getAllWorkloads.mockResolvedValue([fakeWorkload('calm-app')]);
    mockedApi.getRefreshStatus.mockRejectedValue(new Error('status down'));

    render(<Home />);

    await waitFor(() => {
      expect(screen.getByText('calm-app')).toBeInTheDocument();
    });
    expect(screen.queryByText(/Scan in progress/)).not.toBeInTheDocument();
  });

  it('stops polling after unmount', async () => {
    vi.useFakeTimers();
    mockedApi.getAllWorkloads.mockResolvedValue([]);
    mockedApi.getRefreshStatus.mockResolvedValue(scanStatus(true, 1, 5));

    const { unmount } = render(<Home />);
    await act(async () => {});
    expect(mockedApi.getRefreshStatus).toHaveBeenCalledTimes(1);

    unmount();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(HOME_SCAN_POLL_INTERVAL_MS * 3);
    });
    expect(mockedApi.getRefreshStatus).toHaveBeenCalledTimes(1);
  });

  const fakeLimits = {
    enabled: true,
    min_minutes: 1,
    max_minutes: 1440,
    default_expiry_hours: 12,
    min_expiry_hours: 1,
    max_expiry_hours: 168,
  };

  it('passes each card its polling override', async () => {
    mockedApi.getAllWorkloads.mockResolvedValue([
      { ...fakeWorkload('home-poll-a'), namespace: 'ns-a' },
      { ...fakeWorkload('home-poll-a'), namespace: 'ns-b' },
    ]);
    mockedApi.getPollOverrides.mockResolvedValue({
      ...fakeLimits,
      overrides: [
        {
          name: 'home-poll-a',
          namespace: 'ns-a',
          interval_minutes: 15,
          expires_at: null,
          created_at: '2026-12-23T10:00:00Z',
          updated_at: '2026-12-23T10:00:00Z',
          last_polled_at: null,
          last_error: null,
        },
      ],
    });

    const { container } = render(<Home />);

    await waitFor(() => {
      expect(container.querySelectorAll('.poll-override')).toHaveLength(2);
    });
    expect(mockedApi.getPollOverrides).toHaveBeenCalledTimes(1);
    expect(screen.getAllByText('Polling every 15 min')).toHaveLength(1);
    expect(screen.getAllByText('Polling: default schedule')).toHaveLength(1);

    const cards = container.querySelectorAll('.poll-override');
    expect(cards[0]).toHaveTextContent('Polling every 15 min');
    expect(cards[1]).toHaveTextContent('Polling: default schedule');
  });

  it('renders cards without polling controls when overrides fail to load', async () => {
    console.error = vi.fn();
    mockedApi.getAllWorkloads.mockResolvedValue([fakeWorkload('home-poll-fail')]);
    mockedApi.getPollOverrides.mockRejectedValue(new Error('overrides down'));

    const { container } = render(<Home />);

    await waitFor(() => {
      expect(screen.getByText('home-poll-fail')).toBeInTheDocument();
    });
    await waitFor(() => {
      expect(mockedApi.getPollOverrides).toHaveBeenCalledTimes(1);
    });
    expect(container.querySelector('.poll-override')).toBeNull();
    expect(screen.queryByText(/^Error:/)).not.toBeInTheDocument();
  });
});
