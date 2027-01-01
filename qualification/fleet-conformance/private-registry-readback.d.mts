export interface PrivateRegistryReadback {
  schemaVersion: 1;
  node: null | {
    nodeId: string;
    generation: number;
    state: "pending" | "enabled" | "draining" | "paused" | "rejected" | "revoked";
    fingerprint: string;
    capacity: number;
    enrollment: {
      status: "not_pending" | "pending_current" | "pending_expired" | "pending_expiry_missing";
      expiresAt: string | null;
    };
    lastHeartbeatAt: string | null;
    reportedActive: boolean;
    remoteAssignments: number;
  };
}

interface ReadOnlyD1Database {
  prepare(sql: string): {
    bind(...values: unknown[]): {
      first<T = unknown>(): Promise<T | null>;
    };
  };
}

export function readRegistrySnapshot(
  db: ReadOnlyD1Database,
  nodeId: string,
  now?: number,
): Promise<PrivateRegistryReadback>;
