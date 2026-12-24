// Mandatory OpenFront API Key enforcement & sliding-window rate limiter for hvn-elo-worker.
// Never falls back to unauthenticated requests (Section 0.1).

const WINDOW_MS = 10_000;

export function validateOpenFrontAuth(apiKey = process.env.OPENFRONT_API_KEY, userAgent = process.env.OPENFRONT_USER_AGENT) {
  const key = String(apiKey ?? '').trim();
  const ua = String(userAgent ?? '').trim();
  if (!key) {
    throw new Error('OPENFRONT_API_KEY is required and must be non-empty');
  }
  if (!key.startsWith('ofdata_') || key.length <= 'ofdata_'.length) {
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
  constructor(maxReqPer10s) {
    this.maxReq = Math.max(1, Number(maxReqPer10s) || 10);
    this.timestamps = [];
    this.cooldownUntil = 0;
  }

  triggerCooldown(ms) {
    const until = Date.now() + Math.max(250, ms);
    if (until > this.cooldownUntil) {
      this.cooldownUntil = until;
    }
  }

  async acquire() {
    while (true) {
      const now = Date.now();
      if (this.cooldownUntil > now) {
        await sleep(this.cooldownUntil - now);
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
      await sleep(waitMs);
    }
  }
}

export async function fetchAuthenticated(url, auth, limiter, { maxAttempts = 5 } = {}) {
  let attempt = 0;
  while (true) {
    await limiter.acquire();
    attempt += 1;
    const res = await fetch(url, {
      headers: {
        Authorization: `Bearer ${auth.apiKey}`,
        'User-Agent': auth.userAgent,
        Accept: 'application/json'
      }
    });

    if (res.ok) {
      return res;
    }

    if (res.status === 429 || res.status >= 500) {
      if (attempt >= maxAttempts) {
        throw new Error(`HTTP ${res.status} from ${url} after ${attempt} attempts`);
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
      await sleep(waitMs);
      continue;
    }

    throw new Error(`HTTP ${res.status} from ${url}`);
  }
}

function sleep(ms) {
  return new Promise(resolve => setTimeout(resolve, ms));
}
