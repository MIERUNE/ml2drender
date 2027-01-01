// Slow whole processes down, workers included, by pausing them most of the time.
// Chrome's own CPU throttling only reaches the main thread.
// node slow.ts <run ms> <pause ms> <pid>...
const [run, pause, ...pids] = process.argv.slice(2).map(Number);
const cell = new Int32Array(new SharedArrayBuffer(4));
const wait = (ms: number) => { Atomics.wait(cell, 0, 0, ms); };
const signal = (name: 'SIGSTOP' | 'SIGCONT') => {
  for (const pid of pids) try { process.kill(pid, name); } catch { /* The process has ended. */ }
};
process.on('exit', () => { signal('SIGCONT'); });
process.on('SIGTERM', () => { process.exit(); });
process.on('disconnect', () => { process.exit(); });
let started = false;
(function loop() {
  signal('SIGSTOP');
  wait(pause);
  signal('SIGCONT');
  wait(run);
  if (!started) process.send?.(started = true);
  setImmediate(loop);
})();
