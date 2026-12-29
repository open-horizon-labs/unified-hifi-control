// Called only after the tag's Build plan succeeds. One filtered lookup, no polling.
module.exports = async function preemptV4({ github, context, core }) {
  if (context.eventName !== 'push' || !context.ref.startsWith('refs/tags/v')) return;

  const { actions } = github.rest;
  const { data } = await actions.listWorkflowRuns({
    ...context.repo, workflow_id: 'build.yml', event: 'push', branch: 'v4', head_sha: context.sha,
  });
  for (const run of data.workflow_runs) {
    // GitHub exposes the short ref name even for tags. Only branch pushes
    // receive the Verify v4 prefix; a tag named v4 must never be a target.
    if (run.id === context.runId || run.path !== '.github/workflows/build.yml' ||
        run.event !== 'push' || run.head_branch !== 'v4' || run.head_sha !== context.sha ||
        !run.display_title.startsWith('Verify v4:') || run.run_attempt !== 1 ||
        !['queued', 'in_progress', 'pending', 'waiting', 'requested'].includes(run.status)) continue;

    try {
      await actions.cancelWorkflowRun({ ...context.repo, run_id: run.id });
      core.info(`Requested cancellation of duplicate v4 build ${run.id} at ${context.sha}`);
    } catch (error) {
      // A run may complete between lookup and cancellation. Other errors are
      // visible on the best-effort job but cannot stop release publication.
      if (error.status !== 409) throw error;
      core.info(`Build ${run.id} is no longer cancellable`);
    }
  }
};
