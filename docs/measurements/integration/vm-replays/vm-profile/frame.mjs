// The renderer receives fixture bytes exclusively from the local directory.
import {readFileSync} from 'node:fs';
import {join} from 'node:path';

const [binary, directory, rounds] = process.argv.slice(2);
if (!directory || !(Number.isSafeInteger(+rounds) && +rounds > 0)) {
    throw new Error('Expected ml2drender.wasm ASSETS ROUNDS');
}
const string = (p, n) => Buffer.from(api.memory.buffer, p, n).toString();
const host = {
    now: () => performance.now(),
    log: (p, n) => console.log(string(p, n)),
    read(p, n, dest) {
        const name = string(p, n);
        if (/[\\/]/.test(name) || name.includes('..') ||
            !/^(americana\.json$|https:%2F%2F(?:americanamap\.org|tiles\.openstreetmap\.us|font\.americanamap\.org)%2F)/.test(name)) {
            throw new Error('Unexpected fixture name');
        }
        const bytes = readFileSync(join(directory, name));
        if (dest) new Uint8Array(api.memory.buffer, dest, bytes.length).set(bytes);
        return bytes.length;
    },
};
const api = new WebAssembly.Instance(new WebAssembly.Module(readFileSync(binary)), {host}).exports;
api.probe_frames(+rounds);
