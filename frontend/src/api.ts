import axios from 'axios';
import { Workload, Settings, RefreshStatus } from './types';

const API_URL = '/api';

/**
 * Returns the API's message when `body` is an `{error: string}` object
 * without the fields of a RefreshStatus (whose own `error` is the last
 * scan's failure, not a request failure). Otherwise returns null.
 */
const errorBodyMessage = (body: unknown): string | null => {
  if (body === null || typeof body !== 'object' || Array.isArray(body)) {
    return null;
  }
  const record = body as Record<string, unknown>;
  if (typeof record.error !== 'string' || typeof record.running === 'boolean') {
    return null;
  }
  return record.error;
};

/**
 * Pulls the API's message out of a failed request: the `{error}` body of an
 * HTTP error when there is one, else the error's own message.
 */
export const apiErrorMessage = (err: unknown): string => {
  if (axios.isAxiosError(err)) {
    const data = err.response?.data;
    const fromBody = errorBodyMessage(data);
    if (fromBody) return fromBody;
    if (typeof data === 'string' && data.trim() !== '') return data;
  }
  if (err instanceof Error) return err.message;
  return String(err);
};

/** Runs a request and rethrows any HTTP error with the API's message. */
const request = async (send: () => Promise<{ data: unknown }>): Promise<unknown> => {
  try {
    return (await send()).data;
  } catch (err) {
    throw new Error(apiErrorMessage(err));
  }
};

/** Throws the API's message when `data` is an `{error}` body. */
const throwIfErrorBody = (data: unknown): void => {
  const message = errorBodyMessage(data);
  if (message) throw new Error(message);
};

export const api = {
  // Workloads
  getAllWorkloads: async (): Promise<Workload[]> => {
    const data = await request(() => axios.get(`${API_URL}/workloads`));
    throwIfErrorBody(data);
    if (!Array.isArray(data)) {
      throw new Error('Unexpected response from /api/workloads');
    }
    return data as Workload[];
  },

  updateWorkload: async (workload: Workload): Promise<void> => {
    await axios.post(`${API_URL}/workloads/update`, workload);
  },

  upgradeWorkload: async (workload: Workload): Promise<void> => {
    await axios.post(`${API_URL}/workloads/upgrade`, workload);
  },

  /** Starts a full scan (or joins the running one) and returns its status. */
  refreshAll: async (): Promise<RefreshStatus> => {
    const data = await request(() => axios.post(`${API_URL}/workloads/refresh-all`));
    throwIfErrorBody(data);
    return data as RefreshStatus;
  },

  /** Returns the progress of the latest full scan. */
  getRefreshStatus: async (): Promise<RefreshStatus> => {
    const data = await request(() => axios.get(`${API_URL}/workloads/refresh-all`));
    throwIfErrorBody(data);
    return data as RefreshStatus;
  },

  // Settings
  getSettings: async (): Promise<Settings> => {
    const response = await axios.get(`${API_URL}/settings`);
    return response.data;
  },

  getNextScheduleTime: async (): Promise<string> => {
    const response = await axios.get(`${API_URL}/settings/next-schedule-time`);
    // Ensure we're returning a string, not an object
    if (typeof response.data === 'object') {
      console.error('Received object instead of string for next schedule time:', response.data);
      return JSON.stringify(response.data);
    }
    return response.data;
  }
};
