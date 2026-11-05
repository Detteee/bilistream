// Completion needs an actual replacement image; an accepted request or old
// healthy heartbeat cannot prove that a program restarted.
export function restartOutcome(previousBoot, restart, stale = false) {
  if (stale || !previousBoot || !restart?.boot_id) return 'pending';
  if (restart.state === 'failed') return 'failed';
  if (restart.boot_id === previousBoot || restart.state !== 'resumed') return 'pending';
  return restart.stream_preserved === true ? 'preserved' : 'restarted';
}

export function updateCompleted(previousBoot, version, status, expectedVersion) {
  if (version?.version !== expectedVersion) return false;
  if (previousBoot) {
    return ['preserved', 'restarted'].includes(restartOutcome(previousBoot, version.restart));
  }
  // Old/non-Linux runtimes have no continuity protocol. Their preexisting
  // installer status still prevents the current process claiming completion.
  return status?.phase === 'idle';
}

export function updateRestartFailed(previousBoot, version, status) {
  return restartOutcome(previousBoot, version?.restart) === 'failed'
    && (status?.phase === 'restarting' || version.restart.boot_id !== previousBoot);
}
