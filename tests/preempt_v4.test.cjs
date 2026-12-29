const { test } = require('node:test');
const assert = require('node:assert/strict');
const preempt = require('../.github/scripts/preempt-v4.cjs');

const repo = { owner: 'example', repo: 'uhc' };
const tag = { repo, eventName: 'push', ref: 'refs/tags/v4.2.0', sha: 'abc', runId: 42 };
const branch = {
  id: 41, path: '.github/workflows/build.yml', event: 'push', head_branch: 'v4',
  head_sha: tag.sha, display_title: 'Verify v4: Merge release', status: 'queued', run_attempt: 1,
};

async function exercise(runs, context = tag, onCancel = () => {}) {
  const lookups = [], cancelled = [];
  const actions = {
    async listWorkflowRuns(params) {
      lookups.push(params);
      return { data: { workflow_runs: runs } };
    },
    async cancelWorkflowRun(params) {
      onCancel(params.run_id);
      cancelled.push(params);
    },
  };
  await preempt({ github: { rest: { actions } }, context, core: { info() {} } });
  return { lookups, cancelled };
}

test('one scoped lookup retires queued and running duplicates, even with unrelated runs present', async () => {
  const excluded = [
    { id: tag.runId }, { head_sha: 'newer' }, { head_branch: 'integration/v4-2' },
    { head_branch: 'v4.2.0' }, { display_title: 'Release v4' }, { path: '.github/workflows/dj.yml' },
    { status: 'completed' }, { event: 'pull_request' }, { event: 'workflow_dispatch' }, { run_attempt: 2 },
  ];
  const result = await exercise([
    branch, ...excluded.map((changes, i) => ({ ...branch, id: 100 + i, ...changes })),
    { ...branch, id: 40, status: 'in_progress' },
  ]);
  assert.deepEqual(result.lookups, [{ ...repo, workflow_id: 'build.yml', event: 'push', branch: 'v4', head_sha: tag.sha }]);
  assert.deepEqual(result.cancelled, [{ ...repo, run_id: 41 }, { ...repo, run_id: 40 }]);
});

test('non-release events never query or cancel Actions runs', async () => {
  for (const event of [{ ref: 'refs/heads/v4' }, { ref: 'refs/tags/nightly' },
    { eventName: 'pull_request' }, { eventName: 'workflow_dispatch' }]) {
    assert.deepEqual(await exercise([branch], { ...tag, ...event }), { lookups: [], cancelled: [] });
  }
});

test('a build finishing during cancellation does not prevent retiring the next duplicate', async () => {
  const result = await exercise([branch, { ...branch, id: 39 }], tag, id => {
    if (id === 41) throw Object.assign(new Error('Completed'), { status: 409 });
  });
  assert.deepEqual(result.cancelled, [{ ...repo, run_id: 39 }]);
});

test('permission failures remain visible to the non-blocking job', async () => {
  await assert.rejects(exercise([branch], tag, () => {
    throw Object.assign(new Error('Forbidden'), { status: 403 });
  }), { status: 403 });
});
