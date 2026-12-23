export interface Workload {
   name: string;
   namespace: string;
   image: string;
   current_version: string;
   latest_version: string;
   last_scanned: string;
   update_available: 'Available' | 'NotAvailable' | 'Unknown';
   scan_exhausted: string;
   error?: string;
   auto_upgrade?: string | null;
   registry_digest?: string | null;
   running_digest?: string | null;
   digest_status?: 'Unknown' | 'Unchanged' | 'Changed';
   digest_changed_at?: string | null;
   digest_policy?: string | null;
}

export interface Settings {
  system: {
    schedule: string;
    data_dir: string;
    run_at_startup: boolean;
  };
  gitops?: {
    name: string;
    repository_url: string;
  }[];
  notifications?: {
    slack_webhook_url?: string;
    discord_webhook_url?: string;
  };
}

/** Progress of the latest full scan, from GET/POST /api/workloads/refresh-all. */
export interface RefreshStatus {
  running: boolean;
  scanned: number;
  total: number;
  started_at: string | null;
  finished_at: string | null;
  error: string | null;
}
