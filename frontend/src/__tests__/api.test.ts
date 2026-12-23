import { describe, it, expect, vi, beforeEach } from 'vitest';
import axios from 'axios';
import { api, apiErrorMessage } from '../api';
import type { PollOverride, PollOverrides, RefreshStatus } from '../types';

vi.mock('axios', async (importOriginal) => {
  const actual = await importOriginal<typeof import('axios')>();
  return {
    default: {
      get: vi.fn(),
      post: vi.fn(),
      put: vi.fn(),
      delete: vi.fn(),
      isAxiosError: actual.default.isAxiosError,
    },
  };
});

const mockedGet = vi.mocked(axios.get);
const mockedPost = vi.mocked(axios.post);
const mockedPut = vi.mocked(axios.put);
const mockedDelete = vi.mocked(axios.delete);

const httpError = (status: number, data: unknown) =>
  Object.assign(new Error(`Request failed with status code ${status}`), {
    isAxiosError: true,
    response: { status, data },
  });

describe('api', () => {
  beforeEach(() => {
    mockedGet.mockReset();
    mockedPost.mockReset();
    mockedPut.mockReset();
    mockedDelete.mockReset();
  });

  describe('getAllWorkloads', () => {
    it('returns the workload list', async () => {
      mockedGet.mockResolvedValue({ data: [] });
      await expect(api.getAllWorkloads()).resolves.toEqual([]);
      expect(mockedGet).toHaveBeenCalledWith('/api/workloads');
    });

    it('throws the API text when the 200 body is {error}', async () => {
      mockedGet.mockResolvedValue({ data: { error: 'boom' } });
      await expect(api.getAllWorkloads()).rejects.toThrow('boom');
    });

    it('throws when the body is not an array', async () => {
      mockedGet.mockResolvedValue({ data: { foo: 1 } });
      await expect(api.getAllWorkloads()).rejects.toThrow(/Unexpected response/);
    });

    it('throws the API text from an HTTP error body', async () => {
      mockedGet.mockRejectedValue(httpError(500, { error: 'db down' }));
      await expect(api.getAllWorkloads()).rejects.toThrow('db down');
    });
  });

  describe('getRefreshStatus', () => {
    it('returns the status', async () => {
      const status: RefreshStatus = {
        running: true,
        scanned: 3,
        total: 10,
        started_at: '2026-01-01T00:00:00Z',
        finished_at: null,
        error: null,
      };
      mockedGet.mockResolvedValue({ data: status });
      await expect(api.getRefreshStatus()).resolves.toEqual(status);
      expect(mockedGet).toHaveBeenCalledWith('/api/workloads/refresh-all');
    });

    it('returns a status whose last scan failed without throwing', async () => {
      const status: RefreshStatus = {
        running: false,
        scanned: 2,
        total: 5,
        started_at: '2026-01-01T00:00:00Z',
        finished_at: '2026-01-01T00:01:00Z',
        error: 'scan failed',
      };
      mockedGet.mockResolvedValue({ data: status });
      await expect(api.getRefreshStatus()).resolves.toEqual(status);
    });
  });

  describe('refreshAll', () => {
    it('POSTs and returns the status', async () => {
      const status: RefreshStatus = {
        running: true,
        scanned: 0,
        total: 0,
        started_at: '2026-01-01T00:00:00Z',
        finished_at: null,
        error: null,
      };
      mockedPost.mockResolvedValue({ data: status });
      await expect(api.refreshAll()).resolves.toEqual(status);
      expect(mockedPost).toHaveBeenCalledWith('/api/workloads/refresh-all');
    });

    it('throws the API text when the body is {error}', async () => {
      mockedPost.mockResolvedValue({ data: { error: 'no cluster' } });
      await expect(api.refreshAll()).rejects.toThrow('no cluster');
    });
  });

  describe('poll overrides', () => {
    const override: PollOverride = {
      name: 'web/app',
      namespace: 'team a',
      interval_minutes: 5,
      expires_at: '2026-01-01T12:00:00Z',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      last_polled_at: null,
      last_error: null,
    };
    const encodedUrl = '/api/poll-overrides/team%20a/web%2Fapp';

    it('getPollOverrides returns the overrides', async () => {
      const body: PollOverrides = {
        enabled: true,
        min_minutes: 1,
        max_minutes: 1440,
        default_expiry_hours: 12,
        min_expiry_hours: 1,
        max_expiry_hours: 168,
        overrides: [override],
      };
      mockedGet.mockResolvedValue({ data: body });
      await expect(api.getPollOverrides()).resolves.toEqual(body);
      expect(mockedGet).toHaveBeenCalledWith('/api/poll-overrides');
    });

    it('getPollOverrides throws on an unexpected body', async () => {
      mockedGet.mockResolvedValue({ data: { enabled: true, overrides: 'none' } });
      await expect(api.getPollOverrides()).rejects.toThrow(
        'Unexpected response from /api/poll-overrides',
      );
    });

    it('setPollOverride puts the interval and expiry to the encoded path', async () => {
      mockedPut.mockResolvedValue({ data: override });
      await expect(api.setPollOverride('team a', 'web/app', 5, 12)).resolves.toEqual(override);
      expect(mockedPut).toHaveBeenCalledWith(encodedUrl, {
        interval_minutes: 5,
        expires_in_hours: 12,
      });
    });

    it('setPollOverride sends null for no expiry', async () => {
      const forever: PollOverride = { ...override, namespace: 'ops b', name: 'db#1', expires_at: null };
      mockedPut.mockResolvedValue({ data: forever });
      await expect(api.setPollOverride('ops b', 'db#1', 30, null)).resolves.toEqual(forever);
      expect(mockedPut).toHaveBeenCalledWith('/api/poll-overrides/ops%20b/db%231', {
        interval_minutes: 30,
        expires_in_hours: null,
      });
    });

    it('setPollOverride throws the API error text', async () => {
      mockedPut.mockRejectedValue(httpError(400, { error: 'interval_minutes must be from 1 to 1440' }));
      await expect(api.setPollOverride('team a', 'web/app', 0, 12)).rejects.toThrow(
        'interval_minutes must be from 1 to 1440',
      );
    });

    it('removePollOverride deletes the encoded path', async () => {
      mockedDelete.mockResolvedValue({ data: '' });
      await expect(api.removePollOverride('team a', 'web/app')).resolves.toBeUndefined();
      expect(mockedDelete).toHaveBeenCalledWith(encodedUrl);
    });
  });

  describe('apiErrorMessage', () => {
    it('uses a plain-text HTTP error body', () => {
      expect(apiErrorMessage(httpError(502, 'Bad gateway'))).toBe('Bad gateway');
    });

    it('falls back to the error message', () => {
      expect(apiErrorMessage(new Error('Network Error'))).toBe('Network Error');
    });
  });
});
