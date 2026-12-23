import React, { useState, useEffect } from 'react';
import { Workload, RefreshStatus, PollOverrides } from '../types';
import { api } from '../api';
import { WorkloadCard } from './WorkloadCard';
import { SystemInfoCard } from './SystemInfoCard';
import { Link } from 'react-router-dom';

/** How often the home page checks a running scan, in milliseconds. */
export const HOME_SCAN_POLL_INTERVAL_MS = 3000;

const errorText = (err: unknown): string =>
  err instanceof Error ? err.message : String(err);

export const Home: React.FC = () => {
  const [workloads, setWorkloads] = useState<Workload[]>([]);
  const [isLoading, setIsLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [scan, setScan] = useState<RefreshStatus | null>(null);
  const [pollOverrides, setPollOverrides] = useState<PollOverrides | null>(null);

  const fetchWorkloads = async () => {
    setIsLoading(true);
    try {
      const data = await api.getAllWorkloads();
      setWorkloads(data);
      setError(null);
    } catch (err) {
      setError(errorText(err) || 'Failed to fetch workloads');
      console.error(err);
    } finally {
      setIsLoading(false);
    }
  };

  // Kept apart from the workload list: a failure here only hides the polling controls.
  const fetchPollOverrides = async () => {
    try {
      setPollOverrides((await api.getPollOverrides()) ?? null);
    } catch (err) {
      console.error(err);
      setPollOverrides(null);
    }
  };

  useEffect(() => {
    fetchWorkloads();
  }, []);

  useEffect(() => {
    fetchPollOverrides();
  }, []);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let sawRunning = false;

    const schedule = () => {
      if (cancelled) return;
      timer = setTimeout(check, HOME_SCAN_POLL_INTERVAL_MS);
    };

    const check = async () => {
      try {
        const status = await api.getRefreshStatus();
        if (cancelled) return;
        if (status.running) {
          sawRunning = true;
          setScan(status);
          schedule();
          return;
        }
        setScan(null);
        if (sawRunning) fetchWorkloads();
      } catch (err) {
        if (cancelled) return;
        console.error(err);
        // Keep checking while a scan is known to be running; otherwise give up quietly.
        if (sawRunning) schedule();
      }
    };

    check();

    return () => {
      cancelled = true;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, []);

  const banner = scan ? (
    <div className="scan-banner" role="status">
      Scan in progress: scanned {scan.scanned} of {scan.total}, list may be incomplete
    </div>
  ) : null;

  if (isLoading) return <div>{banner}<div>Loading workloads...</div></div>;

  if (error) return <div>{banner}<div>Error: {error}</div></div>;

  if (workloads.length === 0) {
    return (
      <div>
        {banner}
        <div>No workloads found</div>
        <br />
        <br />
        <Link to="/refresh-all">Click to Refresh All</Link>
      </div>
    );
  }

  const pollingFor = (workload: Workload) => {
    if (!pollOverrides) return undefined;
    const { overrides, ...limits } = pollOverrides;
    const override =
      overrides.find((o) => o.name === workload.name && o.namespace === workload.namespace) ?? null;
    return { override, limits, onChange: fetchPollOverrides };
  };

  return (
    <div className="workloads-page">
      {banner}
      <SystemInfoCard workloads={workloads} />

      {workloads.map((workload, index) => (
        <WorkloadCard
          key={index}
          workload={workload}
          onUpdate={fetchWorkloads}
          polling={pollingFor(workload)}
        />
      ))}
    </div>
  );
};
