# X-healthz-store-writes decisions

Slice `X-healthz-store-writes` (runner queue item 3c, brief `briefs/X-healthz-store-writes.md`): on a full disk, store writes failed about every 10 s while `/healthz` kept answering 200, so Docker's and Unraid's health checks never noticed.

## Decisions
- Pending the runner's step 0 ruling on this PR.
