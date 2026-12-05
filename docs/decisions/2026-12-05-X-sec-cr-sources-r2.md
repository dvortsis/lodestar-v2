# X-sec-cr-sources decisions (part 2)

PIPE-04 (important, sources). The detail stays held under `docs/security/v1/README.md` §5. The runner made these calls by message.

## Calls
- **Claims are charged at the emitter.**
  - A plugin's discovery with claims goes on a lane of its own (`lodestar_sources::ClaimsLane`), charged its weight against the pipeline's claims budget (`unverified::CLAIMS_BUDGET_KIB`, weighed by `unverified::claims_kib`) before it's sent. `Emitter::emit` waits for room; `Emitter::try_emit` drops the discovery and counts it, as it does when the channel is full.
  - Intake passes the charge on to the writer unchanged, so one budget covers claims from the emitter to the store: what waits for intake, what intake holds and what the writer holds together stay within it. A discovery with claims that reaches intake another way is charged there, as before.
  - Discoveries without claims keep the count-bounded channel; the pipeline gives every plugin's emitter the lane.
