// Build the Node-API addon for this machine into
// packages/ml2drender-node/native/ml2drender.<platform>-<arch>.node, which that package loads
// in this repository (published, it loads the addon from its platform package).
// On Linux, GLIBC=2.34 links against that glibc version with cargo-zigbuild (on PATH, e.g.
// `pip install cargo-zigbuild ziglang`), so the addon loads on any glibc from 2.34 up.
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync } from 'node:fs';

const glibc = process.platform === 'linux' ? process.env.GLIBC : undefined;
const triple = { x64: 'x86_64', arm64: 'aarch64' }[process.arch as string] + '-unknown-linux-gnu';
execFileSync(
    'cargo',
    glibc
        ? ['zigbuild', '-p', 'ml2d-napi', '--profile', 'native', '--target', `${triple}.${glibc}`]
        : ['build', '-p', 'ml2d-napi', '--profile', 'native'],
    { stdio: 'inherit' },
);
const lib = { darwin: 'libml2d_napi.dylib', win32: 'ml2d_napi.dll' }[process.platform as string] ?? 'libml2d_napi.so';
const dir = 'packages/ml2drender-node/native';
mkdirSync(dir, { recursive: true });
const out = `${dir}/ml2drender.${process.platform}-${process.arch}.node`;
copyFileSync(glibc ? `target/${triple}/native/${lib}` : `target/native/${lib}`, out);
console.log(out);
