const NODE_ID = /^[A-Za-z0-9_-]{1,64}$/;
const FINGERPRINT = /^[a-f0-9]{64}$/;
const STATES = new Set(["pending", "enabled", "draining", "paused", "rejected", "revoked"]);
const ACTIVE_VALUES = new Set([0, 1]);

const READBACK_SQL = `SELECT
    n.node_id, n.generation, n.public_key, n.state, n.capacity,
    n.enrollment_expires_at, n.last_heartbeat_at, n.reported_active,
    (SELECT COUNT(*) FROM runs r WHERE r.worker_id = n.node_id
      AND r.status IN ('claimed', 'running', 'cancel_requested')) AS remote_assignment_count
  FROM fleet_nodes n WHERE n.node_id = ?`;

function requireInteger(value, minimum, field) {
  if (!Number.isSafeInteger(value) || value < minimum) {
    throw new Error(`invalid registry readback field: ${field}`);
  }
  return value;
}

function isoTimestamp(value, field) {
  if (value === null) return null;
  // Soyuz stores millisecond timestamps as positive integers. Zero is not
  // the missing value; accepting it would hide an invalid registry row.
  requireInteger(value, 1, field);
  const timestamp = new Date(value).toISOString();
  return timestamp;
}

async function fingerprint(publicKey) {
  if (typeof publicKey !== "string" || !FINGERPRINT.test(publicKey)) {
    throw new Error("invalid registry readback field: public_key");
  }
  const key = Uint8Array.from(publicKey.match(/.{2}/g), pair => Number.parseInt(pair, 16));
  const digest = await crypto.subtle.digest("SHA-256", key);
  return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
}

function isIntegerBetween(value, minimum, maximum) {
  return Number.isSafeInteger(value) && value >= minimum && value <= maximum;
}

function isOptionalPositiveTimestamp(value) {
  return value === null || isIntegerBetween(value, 1, Number.MAX_SAFE_INTEGER);
}

function hasValidEnrollmentExpiry(row) {
  if (row.state === "pending") {
    return isIntegerBetween(row.enrollment_expires_at, 1, Number.MAX_SAFE_INTEGER);
  }
  return row.enrollment_expires_at === null;
}

function hasValidRowFields(row, requestedNodeId) {
  return [
    row.node_id === requestedNodeId,
    isIntegerBetween(row.generation, 1, 999_999_999),
    STATES.has(row.state),
    isIntegerBetween(row.capacity, 0, 64),
    hasValidEnrollmentExpiry(row),
    isOptionalPositiveTimestamp(row.last_heartbeat_at),
    ACTIVE_VALUES.has(row.reported_active),
    isIntegerBetween(row.remote_assignment_count, 0, Number.MAX_SAFE_INTEGER),
  ].every(Boolean);
}

function validateRow(row, requestedNodeId) {
  if (!row || typeof row !== "object" || !hasValidRowFields(row, requestedNodeId)) {
    throw new Error("registry readback row failed validation");
  }
}

/** Return a small, read-only projection for the private fixture control surface. */
export async function readRegistrySnapshot(db, nodeId, now = Date.now()) {
  if (typeof nodeId !== "string" || !NODE_ID.test(nodeId)) {
    throw new TypeError("invalid node ID for registry readback");
  }
  if (!Number.isSafeInteger(now) || now < 0) throw new TypeError("invalid registry readback time");

  const row = await db.prepare(READBACK_SQL).bind(nodeId).first();
  if (row === null) return { schemaVersion: 1, node: null };
  validateRow(row, nodeId);

  let enrollmentStatus = "not_pending";
  if (row.state === "pending") {
    enrollmentStatus = row.enrollment_expires_at <= now ? "pending_expired" : "pending_current";
  }

  return {
    schemaVersion: 1,
    node: {
      nodeId: row.node_id,
      generation: row.generation,
      state: row.state,
      fingerprint: await fingerprint(row.public_key),
      capacity: row.capacity,
      enrollment: {
        status: enrollmentStatus,
        expiresAt: row.state === "pending" ? isoTimestamp(row.enrollment_expires_at, "enrollment_expires_at") : null,
      },
      lastHeartbeatAt: isoTimestamp(row.last_heartbeat_at, "last_heartbeat_at"),
      reportedActive: row.reported_active === 1,
      remoteAssignments: row.remote_assignment_count,
    },
  };
}
