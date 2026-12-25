#!/usr/bin/env node
// Tier 2 Zstd cold archive compactor + optional legacy deleted-account sync (Section 3.2).
// - Cold feature archival is opt-in via FEATURE_ARCHIVE_ENABLED=true/1 (default false)
//   and only archives elo_mode='full' rows so unpromoted features are never deleted.
// - Legacy deletion sync is opt-in via COMPACTOR_DELETION_SYNC=true/1 (default false);
//   hvn-elo's Rust poller runs authoritative purge_deleted_players.
// - Exports player_features older than 30 days into level-15 Zstd .features.ndjson.zst archives
// - Runs PRAGMA incremental_vacuum after archival pruning
// - When enabled, polls /public/players/recently-deleted?since=<deleted_players_last_sync> under 10 req/10s cap

import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

import { requireOpenFrontAuth, SlidingRateLimiter, fetchAuthenticated } from './auth.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

const API_BASE = (process.env.OPENFRONT_API_BASE || 'https://api.openfront.io').replace(/\/+$/, '');
const DATA_DIR = path.resolve(process.env.HVN_DATA_DIR || path.join(REPO_ROOT, 'data'));
const ARCHIVES_DIR = path.join(DATA_DIR, 'archives');
const ARCHIVE_AFTER_DAYS = Math.max(30, Number(process.env.FEATURE_ARCHIVE_DAYS || 30));
const limiter = new SlidingRateLimiter(10);

function isEnvEnabled(name) {
  const raw = String(process.env[name] || '').trim().toLowerCase();
  return raw === 'true' || raw === '1';
}

function resolveSqlitePath() {
  const raw = process.env.DATABASE_URL || path.join(DATA_DIR, 'hvn-elo.db');
  return raw.replace(/^sqlite:\/\//, '').replace(/^sqlite:/, '').split('?')[0];
}

function getSyncState(db, key) {
  const row = db.prepare('SELECT value FROM sync_state WHERE key = ?').get(key);
  return row ? row.value : null;
}

function setSyncState(db, key, value) {
  const now = new Date().toISOString();
  db.prepare(
    `INSERT INTO sync_state (key, value, updated_at) VALUES (?, ?, ?)
     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at`
  ).run(key, value, now);
}

export function archiveColdPlayerFeatures(db) {
  fs.mkdirSync(ARCHIVES_DIR, { recursive: true });
  const cutoffIso = new Date(Date.now() - ARCHIVE_AFTER_DAYS * 86_400_000).toISOString();

  const coldRows = db.prepare(
    `SELECT pf.*, substr(m.started_at, 1, 7) AS ym
     FROM player_features pf
     JOIN matches m ON m.external_id = pf.game_id
     WHERE m.started_at < ? AND m.elo_mode = 'full'`
  ).all(cutoffIso);

  if (coldRows.length === 0) {
    return 0;
  }

  const byMonth = new Map();
  const gameIds = new Set();
  for (const r of coldRows) {
    const ym = r.ym || 'unknown';
    if (!byMonth.has(ym)) byMonth.set(ym, []);
    const { ym: _ignore, ...featureRow } = r;
    byMonth.get(ym).push(JSON.stringify(featureRow));
    gameIds.add(r.game_id);
  }

  for (const [ym, lines] of byMonth.entries()) {
    const archivePath = path.join(ARCHIVES_DIR, `${ym}.features.ndjson.zst`);
    let existingText = '';
    if (fs.existsSync(archivePath)) {
      existingText = zlib.zstdDecompressSync(fs.readFileSync(archivePath)).toString('utf8');
    }
    const merged = existingText + lines.join('\n') + '\n';
    const compressed = zlib.zstdCompressSync(Buffer.from(merged, 'utf8'), {
      params: { [zlib.constants.ZSTD_c_compressionLevel]: 15 }
    });
    const tmp = `${archivePath}.tmp`;
    fs.writeFileSync(tmp, compressed);
    fs.renameSync(tmp, archivePath);
  }

  const delStmt = db.prepare('DELETE FROM player_features WHERE game_id = ?');
  db.exec('BEGIN IMMEDIATE');
  try {
    for (const gid of gameIds) {
      delStmt.run(gid);
    }
    db.exec('COMMIT');
  } catch (err) {
    db.exec('ROLLBACK');
    throw err;
  }

  db.exec('PRAGMA incremental_vacuum;');
  console.log(`[storage-compactor] Archived ${coldRows.length} cold feature rows across ${byMonth.size} month(s).`);
  return coldRows.length;
}

export async function syncDeletedAccounts(db, auth = requireOpenFrontAuth()) {
  const defaultSince = new Date(Date.now() - 6 * 86_400_000).toISOString();
  const since = getSyncState(db, 'deleted_players_last_sync') || defaultSince;
  const nowIso = new Date().toISOString();
  const url = `${API_BASE}/public/players/recently-deleted?since=${encodeURIComponent(since)}`;

  const res = await fetchAuthenticated(url, auth, limiter);
  const body = await res.json();
  const ids = Array.isArray(body)
    ? body.map(x => (typeof x === 'string' ? x : x?.publicID || x?.publicId || x?.id)).filter(Boolean)
    : Array.isArray(body?.players)
      ? body.players.map(x => (typeof x === 'string' ? x : x?.publicID || x?.publicId || x?.id)).filter(Boolean)
      : [];

  let redacted = 0;
  let featuresDeleted = 0;
  if (ids.length > 0) {
    const deleteFeaturesStmt = db.prepare(
      'DELETE FROM player_features WHERE player_id IN (SELECT id FROM players WHERE external_id = ?)'
    );
    const redactStmt = db.prepare(
      `UPDATE players
       SET external_id = 'REDACTED:' || id,
           handle = 'REDACTED',
           clan_tag = NULL,
           nation_id = NULL
       WHERE external_id = ?`
    );
    db.exec('BEGIN IMMEDIATE');
    try {
      for (const pubId of ids) {
        const cleanId = String(pubId).trim();
        const delInfo = deleteFeaturesStmt.run(cleanId);
        featuresDeleted += Number(delInfo.changes || 0);
        const info = redactStmt.run(cleanId);
        redacted += Number(info.changes || 0);
      }
      db.exec('COMMIT');
    } catch (err) {
      db.exec('ROLLBACK');
      throw err;
    }
  }

  setSyncState(db, 'deleted_players_last_sync', nowIso);
  console.log(`[storage-compactor] Deletion sync complete (since=${since}, received=${ids.length}, featuresDeleted=${featuresDeleted}, redacted=${redacted}).`);
  return { received: ids.length, featuresDeleted, redacted };
}

async function main() {
  const archiveEnabled = isEnvEnabled('FEATURE_ARCHIVE_ENABLED');
  const deletionSyncEnabled = isEnvEnabled('COMPACTOR_DELETION_SYNC') && !process.argv.includes('--skip-deletion-sync');

  if (!archiveEnabled && !deletionSyncEnabled) {
    console.log('[storage-compactor] Both FEATURE_ARCHIVE_ENABLED and COMPACTOR_DELETION_SYNC are disabled; nothing to do.');
    return;
  }

  const auth = deletionSyncEnabled ? requireOpenFrontAuth() : null;
  const dbPath = resolveSqlitePath();
  const db = new DatabaseSync(dbPath);
  db.exec('PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;');
  try {
    if (archiveEnabled) {
      archiveColdPlayerFeatures(db);
    } else {
      console.log('[storage-compactor] Cold feature archival skipped (FEATURE_ARCHIVE_ENABLED is not enabled).');
    }
    if (deletionSyncEnabled) {
      await syncDeletedAccounts(db, auth);
    } else {
      console.log('[storage-compactor] Legacy deletion sync skipped (COMPACTOR_DELETION_SYNC is not enabled).');
    }
  } finally {
    db.close();
  }
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  await main();
}
