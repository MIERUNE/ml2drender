// Look up the GitHub issues and pull requests behind upstream bugs, and report the closed ones:
//   - `upstream_bugs` in known-failures.json: bugs that we do not copy. The test may pass after a fixture update.
//   - comments `GL JS quirk: <link>` in the code: bugs that we do copy. We can stop once upstream has.
// GITHUB_TOKEN is optional. Exits with 1 if anything needs a look.
import {execFileSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {join, resolve} from 'node:path';

export interface Status {
  state: 'open' | 'closed';
  state_reason?: string | null;
  pull_request?: {merged_at: string | null};
}

/** What to do about a link, or undefined while the bug stands. */
export function verdict({state, state_reason, pull_request}: Status): string | undefined {
  if (state === 'open') return;
  if (pull_request) return pull_request.merged_at ? `merged ${pull_request.merged_at.slice(0, 10)}` : 'closed without merging';
  // Upstream keeps the behavior, so nothing changes here.
  return state_reason === 'not_planned' ? undefined : `closed (${state_reason ?? 'no reason'})`;
}

/** Links in `git grep -n` output, with the places that mention them. */
export function quirks(grep: string): [link: string, place: string][] {
  return [...grep.matchAll(/^(.+?:\d+):.*?quirk: (https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/(?:issues|pull)\/\d+)/gm)].map(
    ([, place, link]) => [link, place],
  );
}

async function look(link: string): Promise<Status> {
  const [owner, repo, , number] = new URL(link).pathname.slice(1).split('/');
  const token = process.env.GITHUB_TOKEN;
  // The issues endpoint answers for pull requests too.
  const response = await fetch(`https://api.github.com/repos/${owner}/${repo}/issues/${number}`, {
    headers: {accept: 'application/vnd.github+json', ...(token && {authorization: `Bearer ${token}`})},
    signal: AbortSignal.timeout(30_000),
  });
  if (!response.ok) throw new Error(`${link}: HTTP ${response.status}`);
  return (await response.json()) as Status;
}

async function main() {
  const root = resolve(import.meta.dirname, '..');
  const policy = JSON.parse(readFileSync(join(root, 'crates/cli/tests/known-failures.json'), 'utf8'));
  const bugs = Object.entries<{links: string[]}>(policy.upstream_bugs);
  const places = new Map<string, string[]>();
  const add = (link: string, place: string) => places.set(link, [...(places.get(link) ?? []), place]);
  for (const [name, {links}] of bugs) for (const link of links) add(link, `known-failures.json: ${name}`);
  // `|| true`: grep exits with 1 when nothing matches.
  const grep = execFileSync('sh', ['-c', 'git grep -n "quirk: https://" -- crates packages || true'], {cwd: root, encoding: 'utf8'});
  for (const [link, place] of quirks(grep)) add(link, place);

  const review = (
    await Promise.all(
      [...places].map(async ([link, where]) => {
        const result = verdict(await look(link));
        return result && `- ${link} ${result}\n${where.map((place) => `  - ${place}`).join('\n')}`;
      }),
    )
  ).filter(Boolean);
  const unreported = bugs.filter(([, {links}]) => links.length === 0).map(([name]) => name);
  console.log(`### Upstream bugs\n\n${places.size} links checked, ${review.length} to review.`);
  if (review.length) console.log(`\n${review.join('\n')}`);
  if (unreported.length) console.log(`\nNo known report upstream: ${unreported.join(', ')}.`);
  if (review.length) process.exitCode = 1;
}

if (import.meta.main) await main();
