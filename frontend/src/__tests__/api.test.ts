import { describe, it, expect, vi, beforeEach } from 'vitest';
import axios from 'axios';
import { api, apiErrorMessage } from '../api';
import type { RefreshStatus } from '../types';

vi.mock('axios', async (importOriginal) => {
  const actual = await importOriginal<typeof import('axios')>();
  return {
    default: {
      get: vi.fn(),
      post: vi.fn(),
      isAxiosError: actual.default.isAxiosError,
    },
  };
});

const mockedGet = vi.mocked(axios.get);
const mockedPost = vi.mocked(axios.post);

const httpError = (status: number, data: unknown) =>
  Object.assign(new Error(`Request failed with status code ${status}`), {
    isAxiosError: true,
    response: { status, data },
  });

describe('api', () => {
  beforeEach(() => {
    mockedGet.mockReset();
    mockedPost.mockReset();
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

  describe('apiErrorMessage', () => {
    it('uses a plain-text HTTP error body', () => {
      expect(apiErrorMessage(httpError(502, 'Bad gateway'))).toBe('Bad gateway');
    });

    it('falls back to the error message', () => {
      expect(apiErrorMessage(new Error('Network Error'))).toBe('Network Error');
    });
  });
});
