import axios from 'axios';
import { Workload, Settings, RefreshStatus, PollOverride, PollOverrides } from './types';

const API_URL = '/api';

/** The URL of one workload's poll override. */
const pollOverrideUrl = (namespace: string, name: string): string =>
  `${API_URL}/poll-overrides/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`;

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

  // Poll overrides
  /** The polling switch, the allowed ranges and every override that has not expired. */
  getPollOverrides: async (): Promise<PollOverrides> => {
    const data = await request(() => axios.get(`${API_URL}/poll-overrides`));
    throwIfErrorBody(data);
    if (
      data === null ||
      typeof data !== 'object' ||
      !Array.isArray((data as Record<string, unknown>).overrides)
    ) {
      throw new Error('Unexpected response from /api/poll-overrides');
    }
    return data as PollOverrides;
  },

  /** Creates or changes the override of one workload and returns it. `null` hours means no expiry. */
  setPollOverride: async (
    namespace: string,
    name: string,
    intervalMinutes: number,
    expiresInHours: number | null,
  ): Promise<PollOverride> => {
    const data = await request(() =>
      axios.put(pollOverrideUrl(namespace, name), {
        interval_minutes: intervalMinutes,
        expires_in_hours: expiresInHours,
      }),
    );
    throwIfErrorBody(data);
    return data as PollOverride;
  },

  /** Removes the override of one workload; succeeds when there was none. */
  removePollOverride: async (namespace: string, name: string): Promise<void> => {
    await request(() => axios.delete(pollOverrideUrl(namespace, name)));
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
