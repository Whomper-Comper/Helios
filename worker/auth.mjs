// Mandatory OpenFront API Key enforcement & dynamic sliding-window rate limiter for hvn-elo-worker.
// Never falls back to unauthenticated requests (Section 0.1).

const WINDOW_MS = 10_000;
const DEFAULT_FETCH_TIMEOUT_MS = 30_000;

/**
 * Value for OPENFRONT_API_KEY / REPLAY_WORKER_TOKEN on machines where a trusted proxy adds the real
 * credential after the request leaves (Claude cloud "network secrets"). No header is sent then.
 */
export const NETWORK_SECRET = 'network-secret';

export function bearerHeader(secret) {
  return secret === NETWORK_SECRET ? {} : { Authorization: `Bearer ${secret}` };
}

export function validateOpenFrontAuth(apiKey = process.env.OPENFRONT_API_KEY, userAgent = process.env.OPENFRONT_USER_AGENT) {
  const key = String(apiKey ?? '').trim();
  const ua = String(userAgent ?? '').trim();
  if (!key) {
    throw new Error('OPENFRONT_API_KEY is required and must be non-empty');
  }
  if (key !== NETWORK_SECRET && (!key.startsWith('ofdata_') || key.length <= 'ofdata_'.length)) {
    throw new Error("OPENFRONT_API_KEY is malformed (must start with 'ofdata_')");
  }
  if (!ua) {
    throw new Error('OPENFRONT_USER_AGENT is required (approved OpenFront bot name)');
  }
  return { apiKey: key, userAgent: ua };
}

export function requireOpenFrontAuth() {
  try {
    return validateOpenFrontAuth();
  } catch (err) {
    console.error(`[FATAL] ${err.message}`);
    process.exit(1);
  }
}

export class SlidingRateLimiter {
  constructor(maxReqPer10s, { onRateLimited = null } = {}) {
    this.maxReq = Math.max(1, Number(maxReqPer10s) || 10);
    this.timestamps = [];
    this.cooldownUntil = 0;
    this.onRateLimited = typeof onRateLimited === 'function' ? onRateLimited : null;
  }

  setMaxReq(nextMaxReq) {
    const n = Number(nextMaxReq);
    if (Number.isFinite(n) && n >= 1) {
      this.maxReq = Math.floor(n);
    }
  }

  getMaxReq() {
    return this.maxReq;
  }

  triggerCooldown(ms) {
    const safeMs = Math.max(250, Number(ms) || 0);
    const until = Date.now() + safeMs;
    if (until > this.cooldownUntil) {
      this.cooldownUntil = until;
    }
    if (this.onRateLimited) {
      try {
        this.onRateLimited(safeMs);
      } catch {
        // ignore callback error
      }
    }
  }

  applyClusterCooldown(ms) {
    const safeMs = Number(ms) || 0;
    if (safeMs <= 0) return;
    const until = Date.now() + safeMs;
    if (until > this.cooldownUntil) {
      this.cooldownUntil = until;
    }
  }

  async acquire(signal) {
    while (true) {
      if (signal?.aborted) {
        throw new Error('aborted');
      }
      const now = Date.now();
      if (this.cooldownUntil > now) {
        await sleep(Math.min(this.cooldownUntil - now, 2_000), signal);
        continue;
      }
      while (this.timestamps.length > 0 && now - this.timestamps[0] >= WINDOW_MS) {
        this.timestamps.shift();
      }
      if (this.timestamps.length < this.maxReq) {
        this.timestamps.push(now);
        return;
      }
      const waitMs = Math.max(25, this.timestamps[0] + WINDOW_MS - now);
      await sleep(Math.min(waitMs, 2_000), signal);
    }
  }
}

export async function fetchAuthenticated(
  url,
  auth,
  limiter,
  { maxAttempts = 5, timeoutMs = DEFAULT_FETCH_TIMEOUT_MS, signal } = {}
) {
  let attempt = 0;
  while (true) {
    await limiter.acquire(signal);
    attempt += 1;

    const timeoutSignal = AbortSignal.timeout(timeoutMs);
    const combinedSignal = signal ? AbortSignal.any([signal, timeoutSignal]) : timeoutSignal;

    let res;
    try {
      res = await fetch(url, {
        headers: {
          ...bearerHeader(auth.apiKey),
          'User-Agent': auth.userAgent,
          Accept: 'application/json'
        },
        signal: combinedSignal
      });
    } catch (err) {
      if (signal?.aborted) throw err;
      if (attempt >= maxAttempts) {
        throw new Error(`Fetch failed for ${url} after ${attempt} attempts: ${err.message}`);
      }
      const waitMs = Math.min(30_000, 1000 * (2 ** (attempt - 1))) + Math.floor(Math.random() * 400);
      await sleep(waitMs, signal);
      continue;
    }

    if (res.ok) {
      return res;
    }

    if (res.status === 429 || res.status >= 500) {
      if (attempt >= maxAttempts) {
        throw httpError(res.status, `HTTP ${res.status} from ${url} after ${attempt} attempts`);
      }
      const retryAfterSec = Number(res.headers.get('retry-after'));
      const baseMs = Number.isFinite(retryAfterSec) && retryAfterSec > 0
        ? retryAfterSec * 1000
        : Math.min(30_000, 1000 * (2 ** (attempt - 1)));
      const jitterMs = Math.floor(Math.random() * 500);
      const waitMs = baseMs + jitterMs;
      if (res.status === 429) {
        limiter.triggerCooldown(waitMs);
      }
      await sleep(waitMs, signal);
      continue;
    }

    throw httpError(res.status, `HTTP ${res.status} from ${url}`);
  }
}

function httpError(status, message) {
  return Object.assign(new Error(message), { status });
}

function sleep(ms, signal) {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(new Error('aborted'));
      return;
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      reject(new Error('aborted'));
    };
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}
