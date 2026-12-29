import { createHash } from 'node:crypto';
import { mkdirSync, renameSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export interface WasmManifest {
  commit: string;
  sha256: string;
  bytes: number;
  updatedAt?: string;
}

const DEFAULT_BASE = 'https://github.com/MIERUNE/ml2drender/releases/download/wasm-main';
const DEFAULT_OUT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../packages/ml2drender/wasm/ml2drender_wasm.wasm');

export async function fetchWasm(options?: {
  baseUrl?: string;
  outPath?: string;
  expectedCommit?: string;
  strictCommit?: boolean;
}) {
  const baseUrl = (options?.baseUrl ?? process.env.WASM_RELEASE_URL ?? DEFAULT_BASE).replace(/\/+$/, '');
  const outPath = options?.outPath ?? DEFAULT_OUT;
  const expectedCommit = options?.expectedCommit ?? process.env.EXPECTED_WASM_COMMIT ?? process.env.WORKERS_CI_COMMIT_SHA;
  const strictCommit = options?.strictCommit ?? process.env.STRICT_WASM_COMMIT === '1';

  const manifestRes = await fetch(`${baseUrl}/wasm-main.json`, { signal: AbortSignal.timeout(30_000) });
  if (!manifestRes.ok) {
    throw new Error(`Failed to fetch wasm-main.json (${manifestRes.status}) from ${baseUrl}`);
  }
  const manifest = (await manifestRes.json()) as WasmManifest;
  if (!manifest.sha256 || !manifest.commit || !Number.isInteger(manifest.bytes)) {
    throw new Error('Invalid wasm-main.json manifest');
  }
  if (expectedCommit && manifest.commit !== expectedCommit) {
    const message = `Wasm manifest commit ${manifest.commit} does not match expected commit ${expectedCommit}`;
    if (strictCommit) throw new Error(message);
    console.warn('Warning:', message);
  }

  const wasmRes = await fetch(`${baseUrl}/ml2drender_wasm.wasm`, { signal: AbortSignal.timeout(60_000) });
  if (!wasmRes.ok) {
    throw new Error(`Failed to fetch ml2drender_wasm.wasm (${wasmRes.status}) from ${baseUrl}`);
  }
  const bytes = Buffer.from(await wasmRes.arrayBuffer());
  if (bytes.byteLength !== manifest.bytes) {
    throw new Error(`Wasm byte length mismatch: expected ${manifest.bytes}, got ${bytes.byteLength}`);
  }
  const digest = createHash('sha256').update(bytes).digest('hex');
  if (digest !== manifest.sha256) {
    throw new Error(`Wasm SHA-256 mismatch: expected ${manifest.sha256}, got ${digest}`);
  }

  mkdirSync(dirname(outPath), { recursive: true });
  const tempPath = `${outPath}.tmp-${process.pid}`;
  writeFileSync(tempPath, bytes);
  renameSync(tempPath, outPath);
  return { manifest, outPath };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { manifest, outPath } = await fetchWasm();
  console.log(`Fetched ${manifest.bytes} bytes (commit ${manifest.commit.slice(0, 7)}) to ${outPath}`);
}
