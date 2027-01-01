#!/usr/bin/env node
// Prune previous completed workflow runs after every run completes.

const workflowFile = process.argv[2];
const token = process.env.GH_TOKEN;
const repo = process.env.GITHUB_REPOSITORY;
const currentRunId = Number(process.env.GITHUB_RUN_ID);

if (!workflowFile || !token || !repo || !Number.isFinite(currentRunId)) {
  console.error('Usage: GH_TOKEN=... GITHUB_REPOSITORY=... GITHUB_RUN_ID=... node scripts/ci-prune-runs.mjs <workflow-file>');
  process.exit(1);
}

const headers = {
  Authorization: `Bearer ${token}`,
  Accept: 'application/vnd.github+json',
  'X-GitHub-Api-Version': '2022-11-28',
};

let deleted = 0;
for (let round = 1; round <= 10; round += 1) {
  const listUrl = `https://api.github.com/repos/${repo}/actions/workflows/${encodeURIComponent(workflowFile)}/runs?per_page=100&page=1`;
  const listRes = await fetch(listUrl, { headers });
  if (!listRes.ok) {
    console.warn(`Warning: failed to list workflow runs for ${workflowFile} (HTTP ${listRes.status})`);
    break;
  }
  const data = await listRes.json();
  const runs = data.workflow_runs || [];
  if (runs.length === 0) {
    break;
  }
  const targets = runs.filter(
    (r) => r.id !== currentRunId && r.status === 'completed' && r.event !== 'pull_request',
  );
  if (targets.length === 0) {
    break;
  }
  let deletedInRound = 0;
  for (const run of targets) {
    const delRes = await fetch(`https://api.github.com/repos/${repo}/actions/runs/${run.id}`, {
      method: 'DELETE',
      headers,
    });
    if (delRes.status === 404) {
      continue;
    }
    if (!delRes.ok) {
      console.warn(`Warning: failed to delete run ${run.id} (HTTP ${delRes.status})`);
      continue;
    }
    deleted += 1;
    deletedInRound += 1;
  }
  if (deletedInRound === 0) {
    break;
  }
}

console.log(`Pruned ${deleted} previous completed run(s) for ${workflowFile}.`);
