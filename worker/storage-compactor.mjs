#!/usr/bin/env node
// Tier 2 Zstd cold archive compactor + daily OpenFront deleted-account sync (Section 3.2).
// - Mandatory OPENFRONT_API_KEY + OPENFRONT_USER_AGENT fail-fast check
// - Exports player_features older than 30 days into level-15 Zstd .features.ndjson.zst archives
// - Runs PRAGMA incremental_vacuum after archival pruning
// - Polls /public/players/recently-deleted?since=<deleted_players_last_sync> under 10 req/10s cap

import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

import { requireOpenFrontAuth, SlidingRateLimiter, fetchAuthenticated } from './auth.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

// Mandatory fail-fast auth gate (Section 0.1)
const AUTH = requireOpenFrontAuth();

const API_BASE = (process.env.OPENFRONT_API_BASE || 'https://api.openfront.io').replace(/\/+$/, '');
const DATA_DIR = path.resolve(process.env.HVN_DATA_DIR || path.join(REPO_ROOT, 'data'));
const ARCHIVES_DIR = path.join(DATA_DIR, 'archives');
const ARCHIVE_AFTER_DAYS = Math.max(30, Number(process.env.FEATURE_ARCHIVE_DAYS || 30));
const limiter = new SlidingRateLimiter(10);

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
     WHERE m.started_at < ?`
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

export async function syncDeletedAccounts(db) {
  const defaultSince = new Date(Date.now() - 6 * 86_400_000).toISOString();
  const since = getSyncState(db, 'deleted_players_last_sync') || defaultSince;
  const nowIso = new Date().toISOString();
  const url = `${API_BASE}/public/players/recently-deleted?since=${encodeURIComponent(since)}`;

  const res = await fetchAuthenticated(url, AUTH, limiter);
  const body = await res.json();
  const ids = Array.isArray(body)
    ? body.map(x => (typeof x === 'string' ? x : x?.publicID || x?.publicId || x?.id)).filter(Boolean)
    : Array.isArray(body?.players)
      ? body.players.map(x => (typeof x === 'string' ? x : x?.publicID || x?.publicId || x?.id)).filter(Boolean)
      : [];

  let redacted = 0;
  if (ids.length > 0) {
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
        const info = redactStmt.run(String(pubId).trim());
        redacted += Number(info.changes || 0);
      }
      db.exec('COMMIT');
    } catch (err) {
      db.exec('ROLLBACK');
      throw err;
    }
  }

  setSyncState(db, 'deleted_players_last_sync', nowIso);
  console.log(`[storage-compactor] Deletion sync complete (since=${since}, received=${ids.length}, redacted=${redacted}).`);
  return { received: ids.length, redacted };
}

async function main() {
  const dbPath = resolveSqlitePath();
  const db = new DatabaseSync(dbPath);
  db.exec('PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;');
  try {
    archiveColdPlayerFeatures(db);
    if (!process.argv.includes('--skip-deletion-sync')) {
      await syncDeletedAccounts(db);
    }
  } finally {
    db.close();
  }
}

await main();
