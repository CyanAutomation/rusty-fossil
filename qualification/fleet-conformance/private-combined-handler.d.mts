interface PrivateCombinedDatabase {
  prepare(sql: string): {
    bind(...values: unknown[]): {
      first<T = unknown>(): Promise<T | null>;
    };
    first<T = unknown>(): Promise<T | null>;
    all<T = unknown>(): Promise<{ results: T[] }>;
  };
}

interface PrivateCombinedEnv {
  SOYUZ_ENVIRONMENT: string;
  RF_PRIVATE_COMBINED_PORT: string;
  RF_FIXTURE_CONTROL: string;
  RF_FIXTURE_HOSTNAME: string;
  DB: PrivateCombinedDatabase;
}

interface CombinedWorker {
  fetch(request: Request, env: PrivateCombinedEnv, context: ExecutionContext): Promise<Response>;
}

export function handlePrivateCombinedRequest(
  request: Request,
  env: PrivateCombinedEnv,
  context: ExecutionContext,
  combined: CombinedWorker,
): Promise<Response>;
