# X-index-enospc-recover decisions

The search indexer recovers by itself after the disk fills: a commit cut short by ENOSPC leaves no state that breaks later commits, stops or counts. Entries follow once the runner approves the step 0 plan.
