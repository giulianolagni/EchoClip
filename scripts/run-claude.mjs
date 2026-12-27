#!/usr/bin/env node
/**
 * Resilient Claude Code headless runner for EchoClip.
 * Zero external dependencies. Cross-platform (Windows & Linux).
 *
 * Usage:
 *   node scripts/run-claude.mjs --effort <medium|high> --prompt-file .agent/prompt.txt [--resume <session_id>]
 */

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const AGENT_DIR = path.resolve(process.cwd(), '.agent');
const LAST_RUN_FILE = path.join(AGENT_DIR, 'last-run.json');
const LOG_FILE = path.join(AGENT_DIR, 'runs.log');

const MAX_TOTAL_WAIT_MS = 6 * 60 * 60 * 1000; // 6 hours
const BACKOFF_SCHEDULE_MS = [2, 5, 15, 15].map((m) => m * 60 * 1000);
const HEARTBEAT_MS = 60 * 1000;
const RESET_MARGIN_MS = 2 * 60 * 1000;

const LIMIT_PATTERNS = [
  /rate[\s_-]?limit/i,
  /usage[\s_-]?limit/i,
  /hit your limit/i,
  /limit reached/i,
  /\bresets\b/i,
  /\b429\b/,
  /too many requests/i,
  /\boverloaded\b/i,
];

const RESUME_FALLBACK_PREFIX =
  'A tentativa anterior foi interrompida por limite de uso. Verifique git status e git diff e continue exatamente de onde parou sem refazer o que já está pronto.\n\n';

function parseArgs(argv) {
  let effort = 'high';
  let promptFile = null;
  let resume = null;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--effort' && argv[i + 1]) {
      effort = argv[++i];
    } else if (arg === '--prompt-file' && argv[i + 1]) {
      promptFile = argv[++i];
    } else if (arg === '--resume' && argv[i + 1]) {
      resume = argv[++i];
    } else if (arg === '--help' || arg === '-h') {
      console.log(
        'Usage: node scripts/run-claude.mjs --effort <medium|high> --prompt-file <path> [--resume <session_id>]',
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown or incomplete argument: ${arg}`);
    }
  }

  if (!promptFile) {
    throw new Error('--prompt-file is required');
  }
  if (!['low', 'medium', 'high'].includes(effort)) {
    throw new Error(`Invalid --effort value: ${effort}`);
  }

  return { effort, promptFile: path.resolve(process.cwd(), promptFile), resume };
}

function ensureAgentDir() {
  fs.mkdirSync(AGENT_DIR, { recursive: true });
}

function appendLog(message) {
  ensureAgentDir();
  const line = `[${new Date().toISOString()}] ${message}\n`;
  fs.appendFileSync(LOG_FILE, line, 'utf8');
}

function saveLastRun(record) {
  ensureAgentDir();
  fs.writeFileSync(LAST_RUN_FILE, JSON.stringify(record, null, 2), 'utf8');
}

function extractJsonAndSession(stdout) {
  const trimmed = stdout.trim();
  if (!trimmed) return { parsed: null, sessionId: null, isError: false, errorText: '' };

  let parsed = null;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    // Fallback: try parsing the last JSON object line
    const lines = trimmed.split(/\r?\n/).reverse();
    for (const line of lines) {
      try {
        const candidate = JSON.parse(line);
        if (candidate && typeof candidate === 'object') {
          parsed = candidate;
          break;
        }
      } catch {
        // continue searching
      }
    }
  }

  if (!parsed || typeof parsed !== 'object') {
    return { parsed: null, sessionId: null, isError: false, errorText: '' };
  }

  const sessionId =
    typeof parsed.session_id === 'string' && parsed.session_id.trim()
      ? parsed.session_id.trim()
      : null;
  const isError = Boolean(parsed.is_error || parsed.error);
  const errorText = [
    typeof parsed.error === 'string' ? parsed.error : parsed.error ? JSON.stringify(parsed.error) : '',
    isError && typeof parsed.result === 'string' ? parsed.result : '',
  ]
    .filter(Boolean)
    .join('\n');

  return { parsed, sessionId, isError, errorText };
}

function isLimitError(exitCode, stdout, stderr, jsonInfo) {
  const failed = exitCode !== 0 || jsonInfo.isError;
  if (!failed) return false;

  const haystack = `${jsonInfo.errorText}\n${stderr}\n${exitCode !== 0 ? stdout : ''}`;
  return LIMIT_PATTERNS.some((re) => re.test(haystack));
}

function parseResetDelayMs(text) {
  if (!text) return null;
  const now = new Date();

  // 1. ISO timestamp (e.g., 2026-12-27T06:00:00Z)
  const isoMatch = text.match(/(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)/);
  if (isoMatch) {
    const target = new Date(isoMatch[1]);
    if (!Number.isNaN(target.getTime()) && target.getTime() > now.getTime()) {
      return target.getTime() - now.getTime() + RESET_MARGIN_MS;
    }
  }

  // 2. Time like "resets 3am", "resets at 3:30pm", "resets at 14:30"
  const timeMatch = text.match(/resets(?:\s+at)?\s+(\d{1,2})(?::(\d{2}))?\s*(am|pm)?/i);
  if (timeMatch) {
    let hour = Number.parseInt(timeMatch[1], 10);
    const minute = timeMatch[2] ? Number.parseInt(timeMatch[2], 10) : 0;
    const ampm = timeMatch[3]?.toLowerCase();

    if (ampm === 'pm' && hour < 12) hour += 12;
    if (ampm === 'am' && hour === 12) hour = 0;

    if (hour >= 0 && hour <= 23 && minute >= 0 && minute <= 59) {
      const target = new Date(now);
      target.setHours(hour, minute, 0, 0);
      if (target.getTime() <= now.getTime()) {
        target.setDate(target.getDate() + 1);
      }
      const diff = target.getTime() - now.getTime();
      if (diff > 0 && diff <= 24 * 60 * 60 * 1000) {
        return diff + RESET_MARGIN_MS;
      }
    }
  }

  return null;
}

function claudeBinary() {
  return process.platform === 'win32' ? 'claude.exe' : 'claude';
}

function runClaudeProcess(args, stdinText) {
  return new Promise((resolve) => {
    const child = spawn(claudeBinary(), args, {
      stdio: ['pipe', 'pipe', 'pipe'],
      windowsHide: true,
    });

    let stdout = '';
    let stderr = '';

    child.stdout.on('data', (chunk) => {
      stdout += chunk.toString('utf8');
    });

    child.stderr.on('data', (chunk) => {
      stderr += chunk.toString('utf8');
    });

    child.on('error', (err) => {
      resolve({ exitCode: 1, stdout, stderr: `${stderr}\n${err.message}`.trim() });
    });

    child.on('close', (code) => {
      resolve({ exitCode: code ?? 1, stdout, stderr });
    });

    if (stdinText !== null) {
      child.stdin.write(stdinText, 'utf8');
    }
    child.stdin.end();
  });
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitWithHeartbeat(waitMs, remainingBudgetMs) {
  const actualWait = Math.min(waitMs, remainingBudgetMs);
  const deadline = Date.now() + actualWait;

  while (Date.now() < deadline) {
    const leftMs = deadline - Date.now();
    const leftMin = Math.max(1, Math.ceil(leftMs / 60000));
    console.log(`[CLAUDE LIMIT] aguardando reset... faltam ${leftMin}m`);
    await sleep(Math.min(HEARTBEAT_MS, leftMs));
  }

  return actualWait;
}

async function pingUntilAvailable(totalWaitedRef) {
  let pingBackoffIdx = 0;

  while (totalWaitedRef.ms < MAX_TOTAL_WAIT_MS) {
    appendLog('Sending availability ping to Claude');
    const res = await runClaudeProcess(['-p', 'ok', '--max-turns', '1', '--output-format', 'json'], null);
    const jsonInfo = extractJsonAndSession(res.stdout);

    if (res.exitCode === 0 && !jsonInfo.isError) {
      appendLog('Availability ping succeeded');
      return true;
    }

    if (!isLimitError(res.exitCode, res.stdout, res.stderr, jsonInfo)) {
      appendLog(`Ping failed with non-limit error (code=${res.exitCode}): ${res.stderr.slice(0, 200)}`);
      return false;
    }

    const combined = `${jsonInfo.errorText}\n${res.stderr}\n${res.stdout}`;
    const parsedWait = parseResetDelayMs(combined);
    const waitMs =
      parsedWait ??
      BACKOFF_SCHEDULE_MS[Math.min(pingBackoffIdx, BACKOFF_SCHEDULE_MS.length - 1)];
    pingBackoffIdx += 1;

    const remaining = MAX_TOTAL_WAIT_MS - totalWaitedRef.ms;
    appendLog(`Ping still rate-limited; waiting ${Math.ceil(Math.min(waitMs, remaining) / 60000)}m`);
    totalWaitedRef.ms += await waitWithHeartbeat(waitMs, remaining);
  }

  return false;
}

async function main() {
  const { effort, promptFile, resume: initialResume } = parseArgs(process.argv.slice(2));
  const originalPrompt = fs.readFileSync(promptFile, 'utf8');

  let activeSessionId = initialResume;
  let resumeAttemptedAfterLimit = false;
  let fallbackPrefixApplied = false;
  let backoffIdx = 0;
  let attempt = 0;
  const totalWaited = { ms: 0 };

  while (true) {
    attempt += 1;
    const args = ['-p', '--dangerously-skip-permissions', '--output-format', 'json', '--effort', effort];
    if (activeSessionId) {
      args.push('--resume', activeSessionId);
    }

    const promptToSend = fallbackPrefixApplied
      ? `${RESUME_FALLBACK_PREFIX}${originalPrompt}`
      : originalPrompt;

    appendLog(
      `Attempt #${attempt} start (effort=${effort}, resume=${activeSessionId ?? 'none'}, fallbackPrefix=${fallbackPrefixApplied})`,
    );

    const startedAt = new Date().toISOString();
    const res = await runClaudeProcess(args, promptToSend);
    const finishedAt = new Date().toISOString();
    const jsonInfo = extractJsonAndSession(res.stdout);

    if (jsonInfo.sessionId) {
      activeSessionId = jsonInfo.sessionId;
    }

    const limitHit = isLimitError(res.exitCode, res.stdout, res.stderr, jsonInfo);

    saveLastRun({
      startedAt,
      finishedAt,
      attempt,
      effort,
      promptFile,
      exitCode: res.exitCode,
      session_id: activeSessionId,
      isError: jsonInfo.isError,
      limitHit,
      result: jsonInfo.parsed,
      stdout: res.stdout,
      stderr: res.stderr,
    });

    if (res.exitCode === 0 && !jsonInfo.isError) {
      appendLog(`Attempt #${attempt} succeeded (session=${activeSessionId ?? 'none'})`);
      const summary =
        jsonInfo.parsed && typeof jsonInfo.parsed.result === 'string'
          ? jsonInfo.parsed.result
          : res.stdout.trim();
      console.log(summary);
      process.exit(0);
    }

    if (limitHit) {
      if (totalWaited.ms >= MAX_TOTAL_WAIT_MS) {
        appendLog(`Aborting after reaching max total wait budget (6h)`);
        console.error('[CLAUDE LIMIT] Tempo máximo de espera (6h) atingido.');
        process.exit(res.exitCode || 1);
      }

      const combined = `${jsonInfo.errorText}\n${res.stderr}\n${res.stdout}`;
      const parsedWait = parseResetDelayMs(combined);
      const waitMs =
        parsedWait ?? BACKOFF_SCHEDULE_MS[Math.min(backoffIdx, BACKOFF_SCHEDULE_MS.length - 1)];
      backoffIdx += 1;

      const remaining = MAX_TOTAL_WAIT_MS - totalWaited.ms;
      const clampedMin = Math.ceil(Math.min(waitMs, remaining) / 60000);
      appendLog(`Attempt #${attempt} hit usage/rate limit; waiting ${clampedMin}m`);

      totalWaited.ms += await waitWithHeartbeat(waitMs, remaining);

      const available = await pingUntilAvailable(totalWaited);
      if (!available) {
        appendLog('Availability ping did not recover within budget');
        console.error('[CLAUDE LIMIT] Ping não recuperou dentro do limite.');
        process.exit(1);
      }

      resumeAttemptedAfterLimit = Boolean(activeSessionId);
      continue;
    }

    // If --resume failed with a non-limit error right after a limit pause, fall back to a fresh session with continuation prefix.
    if (resumeAttemptedAfterLimit && activeSessionId) {
      appendLog(`--resume ${activeSessionId} failed (code=${res.exitCode}); retrying fresh session with continuation prefix`);
      activeSessionId = null;
      resumeAttemptedAfterLimit = false;
      fallbackPrefixApplied = true;
      continue;
    }

    appendLog(`Attempt #${attempt} failed (code=${res.exitCode}): ${(jsonInfo.errorText || res.stderr).slice(0, 300)}`);
    console.error(jsonInfo.errorText || res.stderr || res.stdout);
    process.exit(res.exitCode || 1);
  }
}

main().catch((err) => {
  appendLog(`Fatal runner error: ${err.message}`);
  console.error(err.message);
  process.exit(1);
});
