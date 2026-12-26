#!/usr/bin/env node
// Optional Zstd archive for old rating features. Opt-in with FEATURE_ARCHIVE_ENABLED=true; only
// touches matches that already have a full rating. Deleted OpenFront accounts are purged by the
// server itself (db::purge_deleted_players), which also covers the replay facts.

import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

const DATA_DIR = path.resolve(process.env.HVN_DATA_DIR || path.join(REPO_ROOT, 'data'));
const ARCHIVES_DIR = path.join(DATA_DIR, 'archives');
const ARCHIVE_AFTER_DAYS = Math.max(30, Number(process.env.FEATURE_ARCHIVE_DAYS || 30));

function isEnvEnabled(name) {
  const raw = String(process.env[name] || '').trim().toLowerCase();
  return raw === 'true' || raw === '1';
}

function resolveSqlitePath() {
  const raw = process.env.DATABASE_URL || path.join(DATA_DIR, 'hvn-elo.db');
  return raw.replace(/^sqlite:\/\//, '').replace(/^sqlite:/, '').split('?')[0];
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

function main() {
  if (!isEnvEnabled('FEATURE_ARCHIVE_ENABLED')) {
    console.log('[storage-compactor] FEATURE_ARCHIVE_ENABLED is not enabled; nothing to do.');
    return;
  }
  const db = new DatabaseSync(resolveSqlitePath());
  db.exec('PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;');
  try {
    archiveColdPlayerFeatures(db);
  } finally {
    db.close();
  }
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  main();
}
