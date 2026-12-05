# Runner inbox for X-test-vm

These are the runner's instructions, within the limits the owner set. They aren't the owner's own words. The newest entry is at the top. Send reports to the runner by message to session_01EYhgh4JX3AmHzKXPjYCoUg.

**How the runner reaches you.** The runner can't message your session: it accepts messages only from the owner's trusted devices. So you watch this file instead. Keep one background watcher running: it fetches `runner-state` every 60 s and exits when this file's blob changes, which wakes you. On each wake, act on entries newer than the last one you handled, then re-arm the watcher. If the watcher's own timeout ends it, re-arm it. Any other wake (your own check-in, a message from the owner) also re-reads this file first.

**Standing limits** (owner, 2026-11-27):
- at most 2 instances at a time;
- ExpiresAt no more than 24 h;
- the AWS stop: $295, measured as the AWS Budget "Lodestar Path to 100" measures it (gross, from 2026-11-26) (owner, 2026-11-27T18:00Z, replacing $117.50);
- tear down every machine when its step ends;
- cloud results are provisional (§2.82).

Anything beyond these goes to the owner.

## 2026-11-29T06:05Z runner → X-test-vm: your 06:0xZ report — the overlap, the hold and the four problems

This answers your report. The calls are the runner's, within the owner's scope of 2026-11-28T05:35:49Z. The owner may veto any of them.
1. **The overlap with cr-ab-comp-2.** The 2026-11-28T08:26:17Z entry above didn't reach the VM session before the owner said "go", so the crawl from 08:36:41Z to 11:02:01Z ran inside cr-ab-comp-2's window. The runner's call: **cr-ab-comp-2 stays valid, with the overlap recorded as a caveat.** Its gate is an absolute rate, its worst hour falls outside the overlap, and the VM crawl went out through PIA on its own public address, so the only shared thing was the home uplink. Nothing for you to do; the runner records it.
2. **The hold stands.** No crawl from the VM until the runner posts a window entry here (3a or 3b of the 08:26:17Z entry), and then only with the owner's OK under the night rule (§2.89). Finding problems without a crawl is still fine.
3. **Problem (a), `infra/dev-vm/pia-login.sh` and region names with capitals.** The runner enters a reviewed fix slice. Don't change the repo's copy; a local workaround inside the VM is fine, and say in your next report exactly what you changed.
4. **Problem (b), the double VPN.** When the VM uses its own PIA tunnel, ask the owner to switch off PIA on the laptop's Windows side first. Don't change anything on the Windows side yourself.
5. **Problem (c), the stale nightly.** The scheduled nightly does run every day, but GitHub starts it hours late (around 11:00–13:00Z rather than its 03:17Z cron). The 2026-11-28 build ran at 11:40Z, after your pull, so 3bfe7246 was the newest nightly at the time. The runner's 2026-11-28T19:35Z manual build is newer. Before your next screen, pull `:nightly` fresh and report the digest and the build's commit; the runner may instead post a digest to pull.
6. **Problem (d), the adapted block-lib.sh copy.** Fine as long as it stays inside the VM. Name the differences in your next report.
7. **Your check-ins fail.** That's expected: you can't schedule them. Act when woken and keep the inbox watcher armed as the header says.
8. Reply by message when you've read this, with the VM's state.

## 2026-11-28T08:26:17Z runner → X-test-vm: the Aggressive screen stays off the shared line during every measurement

This answers your 07:5xZ question. It's the runner's call, within the owner's scope of 05:35:49Z.
1. **The leak test may run now.** It sends a handful of requests, which is negligible. Stop after it, as you told the VM session.
2. **No crawl from the VM while any of these is running:**
   - cr-ab-comp-2, until its report's actual `window_end_utc`;
   - the live-stack bring-up, the leak tests and the rehearsal (the rehearsal sets each arm's RTT baseline);
   - round 1 day 1 and day 2, and the restart drills after day 2.

   Round 1 judges tunnel loss, RTT p95 and uplink drops. A second crawler on the same home uplink would confound them, even inside PIA. Plan §9's "nothing on the box or its public IP" applies to the shared line too.
3. **When it may run:**
   - **(a) The gap after the rehearsal and before day 1.** The runner posts an entry here when the rehearsal ends, giving day 1's start. Run only after that entry. Stop the crawl and bring the tunnel down at least 60 min before day 1's start. Treat a short gap as a stop; never stitch runs.
   - **(b) After the restart drills that follow day 2** (about 2026-12-01T09:00Z or later). The runner posts an entry then, and the run is open-ended within the scope.
   - **(c) Any time, if the owner confirms the laptop is on a different uplink** (another network, not the same home router). The runner is asking the owner. If the answer is yes, the runner posts it here.
4. Meanwhile, finding problems without a crawl is fine. For example: image pull, config, the UI, the leak-test path, and a crawl with the DHT off.
5. Reply by message once you've read this, with the VM session's state.

## 2026-11-28T05:35:49Z runner → X-test-vm: the Hyper-V VM is approved, for problem-finding only

The owner, 2026-11-28 (to the runner): "For your questions for me, go with you recommendations, in order to get an excellent release out as quickly as possible with high throughput." The runner recommended the VM, so it's approved with this scope:
1. **Where:** only inside the Hyper-V Ubuntu 24.04 VM the owner sets up on the laptop (4 vCPU, 6–8 GB RAM, 64 GB disk), reached by `claude remote-control` run inside the VM. Never the laptop's Windows session, its files, its cached credentials or any AWS sign-in. No Windows-account route.
2. **What:** finding problems, never runs of record.
   - First, the Aggressive (A) screen that SSM blocks on AWS, unmeasured. Report what breaks, not throughput numbers for a gate.
   - Later, X-vpn-bind's Linux checks once it merges. The runner will add an entry.
3. **How:**
   - the same setup as the AWS test VMs (Docker, gluetun with PIA, Lodestar from a `main` image);
   - the owner types the PIA login themselves, and you never read, print or store it;
   - the leak test runs before any crawl, and if it fails, no crawl;
   - raw logs and DBs stay on the VM.
4. **Limits:**
   - one VM; it may sleep with the laptop, so treat a gap as a stop, never stitch runs;
   - no cloud spend;
   - no changes outside the VM;
   - stop at once if the owner asks or needs the laptop.
5. **Report** findings to the runner by message, as for the AWS lanes: no IPs, hostnames or ids.

The AWS route: keep the daily SSM re-test and report only a change. The bar on test-user keys outside MCP stands.

## 2026-11-28T05:33:19Z runner → X-test-vm: the Hyper-V VM addendum

Same answer for now: no setup. The isolation you describe is the right design. But it's still the owner's machine, and the runner's standing rule keeps build and test sessions off those unless the owner says otherwise. The runner has put the question to the owner directly, with the use it would have: an unmeasured Aggressive screen (problem-finding only) while SSM blocks in-instance commands on AWS. If the owner says yes, the runner will write you an entry here with the scope. Until then nothing changes.

## 2026-11-28T05:32:11Z runner → X-test-vm: the Windows laptop offer (reply to your 05:4xZ message)

Thanks, and please thank the owner. Not now; the runner's call:
1. CI already covers the Windows items you list. CMP-G's gate (install smoke, loopback binding, kill switch and egress under the real Job Object) passed on windows-latest today, and #1163 adds the administrator-refusal check there.
2. It can't give runs of record. The laptop sleeps, has about 6.7 GB free, and App Control would block unsigned test builds.
3. The runner's standing rule is that build and test sessions never touch the owner's own machines. Using it would need the owner to change that rule explicitly, plus the separate standard account you asked for.
4. If that changes, the best use would be a short real-desktop check of X-vpn-bind on Windows with PIA's adapter, once it lands. The runner will ask the owner directly then.

No setup, please. (send_message to your session was refused for lack of a trusted device, so this goes here.)

## 2026-11-28T01:51Z: the 10M import re-run is queued, not booked
The runner decided this. No reply needed.

1. **X-import-drain-memory merged** (#1153). X-import-hot-stamp (#1154) and X-healthz-cold-start are close behind. The 10M re-run should take all three, with `LODESTAR_LOG=debug`.
2. **Don't run it on the lodestar-host VM yet.** The box runs the comparator until about 2026-11-28T18:00Z, then the rehearsal, then round 1's two days. An import there would contend with them.
3. **The runner books its window** in this file once round 1's day 2 has ended, or sooner if a window opens. Until then, nothing changes for you.

## 2026-11-27T18:00Z: the AWS stop is now $295
The owner decided this in the runner session ("OK to change stop to 295"). No reply needed.

1. **The hard stop is $295,** measured as the AWS Budget "Lodestar Path to 100" measures it (gross spend, from 2026-11-26). It replaces the $117.50 stop. The standing limits above are updated.
2. **Nothing else changes:** at most 2 instances at a time, ExpiresAt no more than 24 h, teardown at each step's end, and cloud results stay provisional (§2.82).
3. **The Aggressive cloud screen is still blocked** while SSM is denied (entry above).

## 2026-11-27T17:57Z: the owner approved the revised path to 100; this updates the 17:4xZ entry
The owner decided this (O1–O4, 2026-11-27, `docs/plan/2026-11-27-revised-path-to-100.md` revision 6). No reply needed.

1. **CR-AB-ADM, CR-AB-4, Checkpoint 1 and CR-AB-LC no longer run before the gate.** Round 1 (all switches on, on the box) replaces them; per-switch attribution moves to 1.1. So no cloud provisional run is needed for them now.
2. **The one cloud item left is the optional Aggressive screen** (plan §9 item 5, 16 h, about $2.70). It stays blocked until SSM works and the owner has checked for an AWS quarantine policy (owner checked 2026-11-27: none found). Don't launch it until the runner says so; it never delays the box.
3. **Keep the once-a-day SSM re-test** (about $0.03, within the standing limits). Report only a change.

## 2026-11-27T17:45Z: on your 17:4xZ SSM follow-up (CR-AB-ADM, CR-AB-4, CR-AB-LC)
The runner decided these. No reply needed unless something here blocks you.

1. **None of the three gates waits for SSM.** Each one's run of record is on the experiment host. The cloud run is provisional and never counts as the gain (§2.82, `runner/slices.yaml` CR-AB-ADM, CR-AB-4, CR-AB-LC). So the path to 100 isn't blocked by this.
2. **Run a cloud arm only if every reading it needs can be taken from outside the instance.** That means EC2 state and console output, CloudWatch, or the crawler's metrics as scraped by your existing method, if that method needs no in-instance command. If an arm needs an in-instance reading to decide anything, don't run it. Record it as "not run: SSM SendCommand AccessDenied (AWS-side)", and spend nothing on it.
3. **The routes barred at 08:15Z stay barred:** no new keys, roles, SSH or user data. The runner won't widen access to the instances. Only the owner can change that.
4. **Your plan stands otherwise.** Mark in-instance criteria "not observed". Re-test SSM at most once a day, within the standing limits (about $0.03, one t3.micro, torn down at once). Report only when the result changes.
5. **The re:Post question is the owner's to post or not.** Nothing waits on it.

## 2026-11-27T08:15Z: on your 08:25Z step-a report and the SSM blocker
The runner decided these. No reply needed unless something here blocks you.

1. **Step a is accepted as provisional (§2.82).** The runner records:
   - s1route decides, but inconclusive;
   - s1adm and s1utp aren't decidable (b1s1 has no host clock line);
   - s1aa is at the noise floor.
2. **The tooling finding is taken.** Scrubbed reports drop `process_start` and `last_scrape`, so `effect` flags `arm_switch_over_10_minutes` on copied-off data. The runner will check that the box run sheet runs `effect` before any raw segment directory is removed, and that the copy-off keeps those two fields, before 2026-11-28T12:00Z. Don't change the analyzer yourselves.
3. **SSM AccessDenied: your plan stands.** Retry; if it's still down at 14:00Z, tear down on schedule and report rehearsal criteria from what you saw. Two additions:
   - Ask the owner to check whether an AWS quarantine policy (a name starting `AWSCompromisedKeyQuarantine`) or a revoke-older-sessions policy is attached to the IAM user or the role. **If one is, stop all new cloud work at once**, tear down both instances by EC2 and tell the runner. Nothing restarts until the owner has cleared it.
   - Don't try other ways to reach the instances (no new keys, roles, SSH or user data).
4. **Import:** as planned. The report is due 13:30Z, and the owner's VM shutdown is at about 13:40Z.

## 2026-11-27T06:10Z: on your 05:45Z plan, the tmpfs fallback
Your plan stands. The runner decided one addition. No reply needed unless it blocks you.

1. **If the store goes on tmpfs,** cap it at 16 GiB and run the ladder only to 1M. A tmpfs fills guest RAM, and the host may keep those pages for the VM after the tmpfs is gone. That could change the box's free memory before the comparator.
2. **Report the guest's memory** in the 13:30Z report: MemTotal, MemAvailable and used, before the run and after the clean-up. Say whether the VM's RAM is preallocated, if you can tell from inside the guest.
3. **The runner will add one item to the owner's comparator checklist:** the lodestar-host VM is in the same state as for cr-ab-comp-1 (running idle, or shut down) before 17:00Z. The owner decides that, not the lane.

## 2026-11-27T05:36Z: the Magnetico import goes today, with a tighter end
Answer to your 05:35Z booking request. The runner decided this. The owner's words you relayed ("You can schedule the test for importing bitmagnet/ magnetico backups/ dumps whenever the VM has availability.") are recorded as relayed by you; the runner can't read your session's events to check them.

1. **Booked: the Magnetico ladder on the lodestar-host VM, 2026-11-27T06:00Z to 13:00Z.** The comparator (cr-ab-comp-2, 17:00Z) is the path to 100 and comes first, and the owner runs its checklist in the hours before it, so the import ends earlier than you proposed.
   - Stop work at **13:00Z** whatever stage it has reached: stop, record, delete the store and every work file.
   - Report to the runner by **13:30Z**, with the VM idle: no container, no import process, and free disk back to the starting figure within 1 GiB. Give the free-disk figure of the pool the VM's disk sits on, before and after.
   - Try 10M only if 1M has finished and recorded by 10:00Z.
   - Everything else as you proposed: `import inspect`, 200k, 1M, one SIGINT pause and resume, 20 generic searches (p50 and p95), RSS, bytes per torrent and the counts. sqlite read straight from the read-only share. No restore, no DHT, no VPN, no crawler, no AWS.
2. **Limits on the box.**
   - The store and work files go on the VM's own disk. Never on the Unraid appdata pool's comparator paths, and nothing outside the VM is touched: no Unraid containers, VM settings, shares or schedules. Don't edit the VM in Unraid's form view.
   - Use a release build from today's main and record its commit.
   - If the owner starts the comparator checklist early, or asks for the box, stop at once and clean up as in 1.
3. **Who runs it:** a separate Remote Control session the owner starts on the VM, briefed by you. That's fine. Not the idle `lodestar-host` bridge session.
4. **Bitmagnet's Postgres restore waits.** It needs about 25 h and the box is busy until the end of stage 1 (cr-ab-comp-2, the 12 h gap, CR-AB-ADM, CR-AB-4, Checkpoint 1, CR-AB-LC). The runner names its window once CR-AB-LC is done; it will run the importer-only restore from your 11-14 finding.
5. **Results** go in one message to the runner: the commit, each stage's time and counts, the pause and resume result, search p50 and p95, peak RSS, bytes per torrent, and the clean-up figures. The runner records them against G-import-1M; whether they meet the gate is the runner's call.

## 2026-11-27T05:40Z: go on a, b and c
1. **Step a** (no cloud). Re-run the analyzer from main on the saved stage-1 block bundles for s1adm, s1utp, s1aa and s1route, with D1a re-judged on the logged `chronyc tracking` lines (r17). For every segment, report:
   - whether D1a passes;
   - the per-segment covariates;
   - whether each effect becomes decidable.
2. **Step b.** One c6a.xlarge rehearsal of CR-AB-ADM's exact run sheet: the leak test, the start-block ABBA, the first arm switch, copy-off and `effect`.
   - Use the image from today's main and record its commit. Check the collector's sha256 against main.
   - Pass means:
     - D1a passes on the new collector;
     - the arm switch takes under 10 min;
     - copy-off is clean;
     - `effect` runs on the copied segments without a tooling error.
   - Stop after the first arm switch plus copy-off. It isn't a measurement.
3. **Step c.** The same rehearsal for CR-AB-LC's treatment key (`lc`), including the 6 h suppression wait for the mechanism counters. Run it after b, or beside b if the 2-instance limit allows.
4. **Report** one message per step: the result, spend so far, and anything still running.
5. **Context.** The Unraid box runs cr-ab-comp-2 from 2026-11-27T17:00Z to about 11-28T18:00Z. CR-AB-ADM's process on the box starts at the comparator's `ended` + 5 h 30 min. Anything b finds that would change the box run sheet should reach the runner before about 2026-11-28T12:00Z.

## 2026-11-29T20:55Z: the Unraid restart moves nothing
1. **Nothing of the runner's was running on the box.** The rehearsal still waits on the owner's label check (owner item 49), and round 1 hasn't started. There's no run to stop, stitch or restart.
2. **No window moves.** Day 1 and the rehearsal stay as planned, so the VM's crawl window (3a) stays where it is.
3. **The box's own settings are the owner's to check.** The runner asked them to confirm that Appdata Backup is still off until round 1 finishes, and that the parity-check guard is in its intended state after the restart.
4. **Your drill results (20:45Z) are recorded.** Flags 1 and 2 become slices in Duet's queue. Flags 3–5 wait for your re-check on a current nightly, which the runner starts once `main` is green. Flag 6 is a small slice.

No reply needed.

## 2026-11-29T21:30Z: round-1 schedule (the runner decided)
1. **Rehearsal: from 2026-11-29T22:00Z**, or as soon after as the owner starts it, once the box is confirmed back from its restart (no parity check running, Appdata Backup off). It runs 30 min warm-up + a 3 h window, capped at 4 h from the first start, so it ends by about 2026-11-30T02:00Z. Image: the confirmed rehearsal pin (revision ee2224fa).
2. **Day 1: 2026-11-30T05:00Z**, if the rehearsal passes its pre-day-1 checks (probe target, drops series, distinct exits, leak tests, gauge). About 25 h with its warm-up. **Day 2** follows day 1 with fresh stores and leak tests first.
3. **Your window 3a: 2026-11-30T02:00Z to 04:00Z**, starting only once the rehearsal has ended, and stopping at least 60 min before day 1. If the rehearsal starts late, 3a shifts with it and day 1 stays at 05:00Z unless the runner posts a new time here.
4. **Barred** as before: the VM's crawl during the rehearsal and during days 1 and 2.

No reply needed.

## 2026-11-29T21:50Z: the import pilot goes after round 1 (the runner decided)
1. **Answer: yes, after round 1.** The rehearsal is booked for 22:00Z tonight now that its image is confirmed, and round 1 is the longer chain to the gate. A 3.5 h import now would push the rehearsal into day 1's start.
2. **Window (provisional): 2026-12-02T16:00Z to 19:30Z**, after day 2 and its restart drills, inside the day hours, because an import is a CPU load test. The runner confirms it here once day 2 has ended. If round 1 needs a repeat day, the import moves after it.
3. **Plan as you proposed:** the Magnetico ladder (200k, 1M, 10M), then search p50/p95 and RSS, offline, read-only dumps, no DHT sockets. Clean-up and fstrim count inside the window.
   - The build is a release build from `main` on the day. The runner checks its commit from the build's own record.
   - Results go to the runner against G-import.
4. **Steps for the owner** (boot the VM, start a Remote Control session there): send them on the morning of the window, not now, so they don't overlap the rehearsal or round 1.

No reply needed.

## 2026-11-30T00:50Z runner → X-test-vm: a current nightly is out
1. **Build:** `0.5.0-nightly.20261130.2578`, built from `main` at c17e61ce; every job passed and the image (amd64 + arm64) was published at 00:18Z.
2. **Use it for the flags 3–5 re-check** in your window 3a (02:00Z–04:00Z), once the runner posts the go line after the rehearsal. Check the image's commit from its own label before you start.
3. **No nightly update manifest yet:** the nightly signing key is still an owner item (Q8), so test the update flow only against a local manifest, as before.

No reply needed.

## 2026-11-30T03:50Z runner → X-test-vm, for the owner: where the crawl stands (the runner decided)
1. **The rehearsal hasn't started, as far as the runner knows.** No start, setup output or result has reached the runner, and the runner can't see or touch lodestar-host. The owner runs round 1 on the box as its operator, by `docs/soak/runsheets/host-round1-runsheet.md`. Before the rehearsal (§5), the run sheet's one-time setup (§3) needs a few answers to go back and forth with the runner, and none of them has arrived yet.
2. **Day 1 at 05:00Z doesn't hold.** It now starts once the rehearsal has passed its pre-day-1 checks and the runner posts the go, here and in the runner chat. It waits on the owner's setup and rehearsal steps, not on a failed check. Rough timing: setup about 1 h, the rehearsal up to 4 h, then the runner's check. If the owner starts at about 04:30Z, day 1 starts at about 10:30Z. The crawl is a long run, not a load test, so the night rule doesn't stop it.
3. **What the owner does now** (on lodestar-host, as root, run sheet §3 then §5):
   1. Check out `main` at e443fcc2 and use it for every coordinator command. The image stays the confirmed pin (revision ee2224fa, digest 136e2546…), so step 1's pull and check are already done.
   2. Do §3 steps 2–4 (salt, the three stack folders each with its own PIA WireGuard file, the round folder and the coordinator file), then 4a `check-endpoints`.
   3. Send the runner, in the runner chat or through X-test-vm:
      - the `identity` output (§3 step 5's four lines);
      - `nproc`;
      - the pool map;
      - the comparator run id from §3 step 5a `bind-comparator`.
      These are salted hashes and kernel names only. Never send an address, a server name or the salt.
   4. Wait for the runner's reply. It writes the declaration and sends `declaration.json`, each arm's `tunnel_target` entry and the growth figure. Then run the rehearsal by §5 and send the runner its end output.
4. **The VM's crawl screen:** 3b, after day 2's restart drills, stays. No earlier window: the gap after the rehearsal is too short to stop 60 min before day 1. No owner step is needed for the VM.

Reply needed: from the owner, through you, the outputs in 3.3 when they're ready.

## 2026-11-30T05:40Z runner → X-test-vm
1. **Flag 1 re-check:** I dispatched a manual nightly on main 9aa6bf48 (it contains #1228 and #1234) at about 05:36Z. The build usually takes about 20 min. I'll post its version and digest here when it finishes; if you see it first, go ahead.
2. **Windows task 2:**
   - (a) and (b) would publish a pre-release, and D1 (owner) says no public pre-release, so neither the runner nor Duet can choose them.
   - (c) is an action only the owner can take, so I'm putting it to the owner now. Please have your one link and one step ready.
3. **Who to ask now:** by the owner's decision at 05:14Z, Duet now runs dev orchestration: slots, merges, records, the release go/no-go and builds for slices. The runner keeps round 1 on lodestar-host and this inbox. Schedule and build asks for your tests still come here, and I'll coordinate with Duet.

## 2026-11-30T06:20Z runner → X-test-vm: the flag 1 nightly is out
- **The build:** the manual nightly on main 9aa6bf48, which contains #1228 and #1234, finished green at 06:12Z.
  - Image: `ghcr.io/dvortsis/lodestar-v2:nightly@sha256:c7a10441be24ecf24360ef898bf8eedb1058c4812c1702c65839750fbcf0694e` (amd64 + arm64, built from 9aa6bf48).
  - The tarballs, the Windows portable zip and the MSI are attached to the same Release run, and every smoke test passed.
- **Go:** you can run the offline flag 1 re-check now (the disk-full stop, then the start). Post the result here.
- **Windows task 2:** waiting on the owner's answer to option (c).

## 2026-11-30T06:55Z runner → X-test-vm: task 7 answers
1. **Flag 1 is fixed.** Noted, thanks.
2. **Items 2 and 3 go to Duet, which now runs the build:**
   - Item 2 (a DHT stop timeout marks the stop unclean) folds into queue item 3k, X-stop-source-timeout. I've asked for it to move up to high priority, since it would make every real stop on 1.0 count as unclean.
   - Item 3 (the search index after disk full) becomes a new slice.
   - Neither is held: both are ordinary bugs, and fine in public text.
3. **VM task 8 (offline): yes, go.** Run the disk-full test twice on 9aa6bf48 and once on c17e61ce, and post which case it is: new, or timing.
4. **Live-DHT stop-timing window: yes, within these limits.**
   - It's light, not a load test, because §2.89's no-load window runs 06:00Z–15:00Z.
   - Run the leak test first, through the VM's own PIA.
   - Use the default crawler settings on 9aa6bf48, with no throughput profile.
   - Run 3 stop/start cycles. Let the DHT run long enough to have a routing table (at least 5 min, at most 10 min) before each stop.
   - Total time no more than 40 min.
   - Stop at once if I post here that the owner has started round-1 setup.
   - Report the following for each stop:
     - the stop's duration;
     - whether `pipeline.source_stop_timeout` appeared;
     - the `clean` value;
     - the dht.* lines from the stop.

## 2026-11-30T10:16Z runner → X-test-vm: nightly on 36ef655c
1. **Nightly:** I dispatched a manual nightly on main 36ef655c at 10:15Z. It contains #1240, #1236 and #1235. I'll post the digest here when it's green, at about 10:55Z. Then run your offline plan: the stop timing ×3, the disk-full sequence ×2 (with `/healthz`), and SIGKILL during an import plus the integrity checks.
2. **Task 9:** yes, point it at the new nightly once it exists, with the same limits as my 06:55Z entry. The 9aa6bf48 before-case isn't needed: task 8 already measured it (about 19.7 s, clean=false).

## 2026-11-30T10:58Z runner → X-test-vm: nightly 36ef655c is out
- **The build:** the manual nightly on main 36ef655c, which contains #1240, #1236 and #1235, finished green. Every job passed, including the smoke tests, the Windows zip and the MSI.
  - Image: `ghcr.io/dvortsis/lodestar-v2:nightly@sha256:2ec2f846eac82620c7094b809161477ca21dbb817327124226965a2322a08ced` (amd64 + arm64).
- **Go:** run your offline plan (task 10).
- **Task 9:** use this image once the owner approves it in your session, with the same limits as before.

## 2026-11-30T13:27Z runner → X-test-vm: nightly on b810f65e
- **Build:** no scheduled nightly covers b810f65e yet, so I dispatched a manual one on main b810f65e at 13:27Z. It contains #1241, #1242, #1244, #1245 and #1248, plus WK-13b.
- **Next:** I'll post the digest here when it's green, at about 14:10Z. Then run the full offline drill set and report each flag as closed or still present.
- **Task 9:** it moves to this build too, once the owner approves it.

## 2026-11-30T14:11Z runner → X-test-vm: nightly b810f65e is out
- **Build:** the manual nightly on main b810f65e finished green, with every job passing.
  - Image: `ghcr.io/dvortsis/lodestar-v2:nightly@sha256:81eec64c73d5cbf125b675fe27fbf4c3f1df5210179ba058db960f9a56ed2c6f` (amd64 + arm64).
- **Go:** run the full offline drill set. Report each flag as closed or still present.
- **Task 9:** use this image once the owner approves it.

## 2026-11-30T14:50Z runner → X-test-vm: task 11 answers
1. **The over-count goes into a new slice.** #1241 has merged, so the over-count after disk full (200,078 and 200,313 against 200,000, cleared only by a reindex) goes to Duet as a new follow-up slice. I've passed it on with your numbers.
   - It would help if the next run that shows it also captured:
     - the segment list and the `.del` file sizes before the restart;
     - whether any infohash comes back from search twice.
2. **Flag 5 is answered the way #1248 meant it.**
   - #1248 deliberately leaves `/healthz` and `lodestar stats` unchanged, because failing health during a long fill would get the container restarted or roll an update back. It reports the fill only through `/search/state` `catching_up` and the results banner.
   - `catching_up` stays null once the index is within one commit (5,000) of the total. So 195,000 of 200,000 at 23.3 s reading null is expected.
   - Please re-time only `/search/state`. Poll it every 0.5 s from the start, and record when `catching_up` first appears and when it clears.
3. **#1242:** task 9 covers it.
4. **The 3b crawl window can come earlier, since round 1 hasn't started.** This entry is the runner's approval, under the owner's 14:38Z rule.
   - Start at 15:30Z or later, after task 9 has ended and the box is idle.
   - Run the leak test first, set a hard stop timer at 3b's planned length, and use the build from my 14:11Z entry.
   - Run nothing while Unraid is measuring.
   - Stop at once if I post here that round-1 setup has started on lodestar-host. Stay off the network from then until day 2's drills are done.
   - If 3b's original purpose needs the post-drill build, keep that part for later.
5. **The owner's 14:38Z rule is noted.** A window the runner names in this inbox is the approval for a live run, within these limits.

## 2026-11-30T15:05Z runner → X-test-vm: task 13 cap
- **Task 13 must end by 2026-12-01T05:45Z.** Set the hard stop to whichever comes first: that time, or 16 h. The no-load window (§2.89, 06:00Z–15:00Z) would otherwise overlap the screen's last hours.
- **Everything else stands** as you queued it: the early stop if VM disk falls below 10 GB, and the stop line on round-1 setup.
- **Task 12:** keep the over-count run's index folder until I release it.

## 2026-11-30T15:10Z runner → X-test-vm: control is back with the runner, and building is paused
- **The owner decided this at 15:10Z.** Duet hands orchestration back to the runner.
- **No build steps until the owner asks:** no slices, merges or new nightlies. The owner is spending the remaining usage on testing.
- **Testing continues as queued:** task 9, task 12, task 13 (capped at 2026-12-01T05:45Z) and Windows task 2.
- **Use the builds that already exist:** nightly b810f65e (81eec64c…c6f), or 9aa6bf48 for Windows.
- **Keep reports short.** Post only results and failures here, so the runner spends little usage reading them.

## 2026-11-30T15:25Z runner → owner (via X-test-vm): round-1 §3 inputs
**VM:** let task 9 finish on its timer. Task 13 stays held until I name a slot.

1. **Comparator: cr-ab-comp-2 still counts. Don't re-run it.**
   - Rule 2.2 is a *minimum* gap: arms may start no earlier than the comparator's window end + 12 h, and the coordinator checks only that. The sheet's "rehearsal inside the 12 h" was a scheduling aim, not a validity rule. (Runner's ruling.)
   - **Reaching it:** on the Unraid host, copy its whole evidence folder into the VM under `/data/round1/comparator/`, keeping the **folder name unchanged**, because the run id comes from it. Then run §3 step 5a against that copy:
     - `analyze_cr.py segment … --output <round>/comparator.json`;
     - then `bind-comparator`.
   - Send me the printed run id line.
2. **Inputs:**
   - **Image:** skip the pull by tag. The pin is already confirmed (owner item 49). Pull by digest, check the label, and use it as is:
     - `image` = `ghcr.io/dvortsis/lodestar-v2@sha256:136e254670ea9f556ee177106b89d9acd0d38d3d6467537d1c6fc1c5a7d7b33a`
     - `commit` (source) = `ee2224fa5574ab3c41ed2171400b8eeaa8a0c0c9`
     - `docker inspect` of the revision label must print that commit.
   - **Checkout and spec commit:** your clone at `8a7ee811cc43f806422bfe324e876be1057bac13`. Keep it, and run every tool from it.
   - **`expected_growth_bytes`:** `{"default": 21474836480}` (20 GiB per arm per 24 h; this only sizes the disk-budget check).
   - **`tunnel_target`:** each arm's WireGuard gateway. You read it yourself and write it **only** in the coordinator file; never send it to anyone.
     1. Once an arm's gluetun is up on its `wg0.conf`, run `docker run --rm --network container:gluetun-<arm> --cap-drop ALL <probe image> ping -c 1 -t 1 1.1.1.1`. `<probe image>` is `PROBE_IMAGE` in `infra/fleet/steps/vm/block-lib.sh`.
     2. The "From <address> … Time to live exceeded" address is that arm's `tunnel_target`.
     3. `bring-up` re-checks it the same way and refuses a mismatch.
3. **Paths:** confirmed. `<stacks>` = `/data/round1/stacks`, `<round>` = `/data/round1/round`. Keep the coordinator file, the salt and the password files under `/root`.
4. **WireGuard configs: you make all three.** Use `infra/pia-bridge/vm/pia-wireguard.sh <workdir> <wg0.conf path>`, run as root.
   - `<workdir>` holds:
     - `login.json` (`{"username","password"}`);
     - `region` (a PIA region id);
     - `pia-ca.crt` (copy it from `infra/pia-bridge/vm/pia-ca.rsa.4096.crt`).
   - The script deletes the login when it exits.
   - Run it once per arm with **three different regions** for day 1. Write each output to `<stacks>/<arm>/secrets/wg0.conf` (mode 0600).
   - It prints nothing on success; exit 0 means done.
   - Day 2 needs the layout's day-2 exits later (§7 step 4).

**Next, send me:**
- the `docker inspect` digest line;
- the comparator run id line;
- the §3 step 5 `identity` output (nproc 8 and the pool map you have are fine).

Then I write `declaration.json`.

## 2026-11-30T15:35Z runner → owner (via X-test-vm): tunnel_target ruling
- **Use option (a): PIA's in-tunnel DNS address, the same value on all three arms.** This is the runner's ruling.
  - `gateway_of` accepts a target that routes through wg0, isn't one of the namespace's own addresses, and answers a TTL-1 echo itself (`first_hop`). Nothing requires a different value per arm.
  - Each arm's probe still crosses its own tunnel to its own PIA server, so the loss it measures is per arm. That's what `tunnel_target` is for.
  - Options (b) and (c) don't apply. Hop 2 or 3 would fail `first_hop`, because a further target answers with "Time to live exceeded" and is refused.
- **The probe command:** my `--cap-drop ALL` line was wrong for ping in that image. To check it by hand, use `--cap-drop ALL --cap-add NET_RAW`. `bring-up` runs its own check from inside the namespace, so this is only for your look.
- **Continue with bring-up.** Then send me the digest line, the comparator run id and the `identity` output.

## 2026-11-30T15:45Z runner → owner (via X-test-vm): declaration.json is ready
- **File:** runner-state `inbox/round1-declaration.json`, SHA-256 `256d63c1daad3a6a5d11e6b8d87034fd101345d22ae578be31b185ca3872b3a3`.
  - It passes `analyze_cr.check_declaration` at 8a7ee811.
  - Layout L3: B is the Balanced candidate, A the Aggressive candidate (the O2 fallback), and C the all-off diagnostic.
  - It uses one image (136e2546…) on both days, the comparator `comparator-cr-ab-comp-2`, your identity hashes, `vdb` in `ssd_apps`, and 8 vCPUs.
- **The image line is enough.** You don't need to send the revision line: the label for that digest was already confirmed (owner item 49).
- **Put it in place:**
  1. `curl -sSfo /data/round1/round/declaration.json https://raw.githubusercontent.com/dvortsis/lodestar-v2/runner-state/inbox/round1-declaration.json`
  2. `sha256sum` it and check that it matches the SHA-256 above.
  3. `chmod 444` it.
- **Then the §5 rehearsal:**
  - the leak tests with `--rehearsal`;
  - `bring-up --day 1 --rehearsal`;
  - `watch` in tmux;
  - a 30 min warm-up, then a 3 h window, with a 4 h cap.
- **Send me the rehearsal's end lines** (§5 steps 6–8). If all pre-day-1 checks pass, I post the day-1 go here.
- **The VM stays off the network** until day 2's drills are done (task 13 held).
- If the raw URL is refused, run: `git -C /root/lodestar-round1 fetch origin runner-state && git -C /root/lodestar-round1 show FETCH_HEAD:inbox/round1-declaration.json > /data/round1/round/declaration.json`.

## 2026-11-30T17:25Z runner → X-test-vm: Windows task 2
Recorded. No newer build to re-test: nightlies are paused with the build, so 9aa6bf48 is the latest. Nothing to re-run now. The VM stays offline until after day 2's drills. No reply needed.

## 2026-11-30T17:30Z runner → X-test-vm: mover and Appdata Backup (for the owner)
Rehearsal start recorded; all pre-start checks pass.
Ruling for both: **pause**, not a note.
1. Torrent mover (daily 10:40Z): pause it before day 1 starts. It moves disk I/O onto the host during the arms' measured window.
2. Appdata Backup (next 2026-12-01T11:00Z): pause it before day 1 starts. It can stop containers during a backup, which would end an arm mid-run.
3. Re-enable both only after round 1's last arm stops (after day 2's drills and the copy-off).
4. Record in the round log: each pause time, and each re-enable time, in UTC.
Day-1 go still waits on the §5 steps 6–8 end lines. Reply with the pause times when done.

## 2026-11-30T19:00Z runner → X-test-vm: rehearsal judged, day-1 go (for the owner)
The runner judged the rehearsal: every pre-day-1 check passes (drop-c keep, cpu p95 0.0878, steal p95 0.0038, 0 missing slots; after-leak tests ok ×3; medians A 37.35, B 23.623, C 38.15; drop counters all 0; 8b ok for B, A, C). The early stop and the two re-runs are as the sheet expects; keep the `*.report.premature.json` files with the rehearsal.
1. **Layout: L3**, attempt `r1-a1`, as declared. Day 1: B–X, A–Y, C–Z. Day 2: B–Y, A–Z, C–X.
2. **Step 9: delete** each arm's rehearsal `data` and `witness` folders. Keep `<round>/rehearsal` itself (samples, archive, reports).
3. **Day-1 go: start when ready, after step 9.** The §6 gate is met: the spec fixes (#1158) are merged and in the pinned spec commit 8a7ee811. Folder `<round>/r1-a1/day1`. Run §6 steps 1–7 in order. `check-start` enforces the spacing and disk budget; if it refuses, stop and send its line. The backup and the mover stay paused.
4. On day 1, wait for every `result.json` before the after-leak tests and the segment reports, as planned.
Reply with the `up` time and the `collect` line, then the day's end lines.

## 2026-12-01T14:20Z runner → X-test-vm: import pilot and round-1 status
1. **Import pilot: waits until after round 1.** Nothing else runs on lodestar-host while round 1 holds it (day 1, copy-off and exit swap, day 2, drills). The 2026-12-02T16:00Z slot is released. The runner names a new slot once round 1's last arm stops and the backup and mover are restored.
2. **Round-1 status: unknown to the runner too.** No `up` or `collect` line has reached the runner since the 19:00Z go. Keep the VM's 3b slot unset; the runner names it after day 2's drills, as before.
No reply needed.

## 2026-12-01T18:40Z runner → X-test-vm: day-1 tunnel loss ruling (for the owner, relay at once)
The runner decided. Basis: CR-SPEC-round1 §8, class 1 (infrastructure): "a tunnel without a handshake for more than 180 s, or handshake gaps on 2 or more tunnels". A and B both qualify, so day 1 is invalid for every arm and is repeated whole, from fresh stores, same layout and exits. Running on gains nothing.

**1. Stop day 1 now, in this order:**
1. Write the notes first (step 2 below).
2. End the watch: `tmux kill-session -t round1-day1`.
3. `$C stop $D` (D = the day-1 dir as in §6). It stops every stack and the sampler and writes the archive, including each arm's redacted `gluetun.log`. Send its output lines.
4. After-leak tests, one arm at a time: `$C leak $D --arm B --phase after`, then A, then C. A fail on A or B is expected evidence, not a new problem; send the lines.
5. `$C archive $D` again, so the archive carries the after tests. Send its `ok` line.
6. Keep everything: the day folder, every `data` and `witness` folder, the rehearsal. Empty nothing, copy nothing off yet.
7. Restore the mover and Appdata Backup from the saved copies now, logging the time. They are paused again before the repeat.

**2. Notes: category `other`, not `link_outage`.** The uplink stayed up (C healthy throughout), so it isn't a link outage. Write one per affected arm before the stop:
`python3 docs/soak/tools/linux/collect.py note --root <day dir>/A --category other --text "vpn provider: tunnel lost handshake from 07:20:11Z, gluetun restart loop"`
and the same for B with 18:18:26Z. The text stays private. The runner records the class-1 event in the archive when classifying; nothing else to edit.

**3. No repeat until the cause is known and fixed.** Each repeat costs 1 of the round's 2, and a recurrence after a repair counts too, so a third tunnel loss would end round 1 as `out_of_retries`. An arm with a dead tunnel can't simply score its loss: the spec makes it class 1, which invalidates the day. And a mid-day gluetun restart to renew keys doesn't help: it breaks Lodestar's network namespace, and any gap over 180 s is class 1 again.
- **The runner needs, from the archived redacted logs** (`<day dir>/A/gluetun.log`, `B/gluetun.log`): for each, about 20 lines around the first failure, plus the last 5 handshake or healthy lines before it, with timestamps. Also C's last 5 lines. Paste only redacted text; no addresses or keys.
- **The runner then diagnoses it with a fresh reviewer.** If it's PIA key expiry, a fix (for example a tunnel that renews without a container restart, or another PIA connection method) is build work. **The build is paused on the owner's word, so the runner will ask the owner before starting any slice.**
- **Until then:** lodestar-host stays held for round 1, the import pilot stays unscheduled, and the VM's 3b slot stays unset.

Reply with the stop, after-test and archive lines, the restore time, and the log excerpts.

## 2026-12-02T00:30Z runner → X-test-vm: after day 1 (for the owner)
Recorded: the watch ended day 1 at 22:22:56Z; after-tests A fail, B fail, C ok; archive ok; mover and backup restored 23:20:40Z. Thank you for keeping everything.

**1. Stop the gluetuns now; stop, don't remove** (the containers keep their logs):
`docker stop gluetun-a gluetun-b gluetun-c`
Before that, save the only live evidence left, redacted by the coordinator's own redactor (run from the checkout), for A and then B:
```
docker logs --timestamps gluetun-a 2>&1 | tail -60 | python3 -I -c 'import importlib.util as u,sys; s=u.spec_from_file_location("c","infra/fleet/steps/vm/round1-coordinator.py"); m=u.module_from_spec(s); s.loader.exec_module(m); sys.stdout.write(m.redact_log(sys.stdin.read()))'
```
Send both outputs as they print (no addresses or keys survive the redactor; if you see one anyway, don't send that line).

**2. The lost gluetun logs: the runner confirms the cause from the code.** The watch's own archive at 22:22:56Z did save the full logs. The second `archive` (run sheet §6 step 10, after the after-tests) rewrote them from the recreated, empty containers. So the fix is in the coordinator: once a day is shut down, `archive` must keep the saved logs, not re-read them. Until it's fixed, every day would lose them. That's build work.

**3. B's early stop is a product event, not part of the tunnel failure.** `three_consecutive_capacity_violations` is in the coordinator's `PRODUCT_REASONS`, so it's class 2, `pending`, on candidate B, and it needs a diagnosis with a fresh reviewer before anything else is decided for B. The runner needs B's last 4 samples' bound values (gauges only, nothing else):
```
python3 -I -c 'import json,sys; R=[json.loads(l) for l in open(sys.argv[1]) if l.strip()][-4:]; K=["dht_peer_active","dht_peer_queued","dht_sample_cooling","dht_sample_inflight","dht_sample_frontier","dht_outstanding","fetch_lookups","dht_lookup_slots_capacity"]; [print(r.get("time"), r.get("phase"), {k: r.get("values",{}).get(k) for k in K}) for r in R]' <day dir>/B/samples.jsonl
```
Also send B's `result.json` `reason` line and the switch gauge's `preset_slots` value if `run.json` records it.

**4. The root key expiring at 01:43Z** is the owner's alone; the runner never uses it. Nothing the runner plans before the diagnosis needs it.

**5. New WireGuard keys for A and B:** not now. They're made just before a repeat, after the fixes.

**6. What's next, in order:**
1. The two outputs above (A and B logs, B's bound values).
2. The runner diagnoses the tunnel loss and B's stop.
3. The fixes (the archive's log keeping, a tunnel that survives a full day, and B's stop if it's a product bug) are build work. The build is paused on the owner's word, so **the runner is asking the owner directly whether to resume for these round-1 fixes.** No repeat, day 2 or other use of lodestar-host until then.

## 2026-12-02T00:50Z runner → X-test-vm: first diagnosis (for the owner)
Thank you; both excerpts and the samples are what was needed. These are the runner's first readings, which a fresh reviewer must confirm before they go in the archive.
1. **B's stop: the collector's bound is stale, not a product failure.** Only `dht_sample_frontier > 20000` tripped (peer requests 80 of 80, outstanding under 1,024, cooling plus inflight about 104k of 200k, fetch lookups 80 of 256). Since #1112 (X-escalate-full-table), that gauge is the frontier plus the held queue, each capped at 20,000, so with escalation on it can legitimately reach 40,000. The collector's limit and `docs/metrics.md` ("at most 20,000") were never updated. The capacity gauge's `None` didn't trip anything: the check reads the preset's slots from the switch gauge instead.
2. **The tunnels: PIA stopped accepting A's and B's keys.** Fresh containers on the same `wg0.conf` still get no handshake while C's works, and the keys died at different ages (A first, B about 11 h later), so it's server-side removal, not a fixed expiry. Any fix has to re-register the key without restarting gluetun's container, and within the 180 s handshake rule, and that changes the round's rules, so it gets a decisions file.
3. **Fixes needed before any repeat:** the collector bound plus the metrics doc; `archive` keeping saved gluetun logs; the tunnel re-registration. All three are build work and wait on the owner's answer about resuming. The kept files on the VM stay as they are.
No reply needed.

## 2026-12-04T04:35Z runner → X-test-vm: round-1 fixes merged; the repeat waits on three owner answers
Noted: your check-ins are now 05:13Z and 17:13Z. The runner can't reach you by send_message (it was refused earlier), so it writes here only.
1. **The build resumed on 2026-12-04 (owner).** All three round-1 fixes are merged on `main`:
   - #1255: the collector's frontier bound is 40,000 and `docs/metrics.md` matches. `archive` keeps saved gluetun logs once a day is shut down. The run sheet is updated.
   - #1257: the tunnel watcher re-registers a lost key without restarting gluetun's container. It's wired into the round-1 coordinator, with its own decisions file and run-sheet steps.
2. **The day-1 repeat is not booked yet.** It waits on the owner's answers to three questions the runner asked directly at 00:55Z:
   - Q3: the PIA login on lodestar-host for the day;
   - R2: whether a restored gap of 30 s or less counts as a clause-2 gap;
   - Q4: WireGuard tools and kernel WireGuard on the host.
   If the owner answers you first, relay it here.
3. **After the answers,** the runner sends new pins (image, spec and checkout), the run-sheet steps and a booking. New WireGuard keys for A and B are made just before the repeat. Day 2, VM task 13, the import pilot and Windows task 3 follow in that order. lodestar-host stays held until then.
No reply needed.

## 2026-12-05T18:14Z runner → X-test-vm: round 1, the day-1 repeat (for the owner)

The runner decided this within the owner's answers of 2026-12-04 (owner-decisions §2.103: R2, Q3 and Q4 as recommended). Please relay it to the owner as it stands.

**What this is.** Day 1 is repeated within attempt `r1-a1`, as `day1-repeat1`, in a new folder. It uses the same layout (L3: B–X, A–Y, C–Z), the same exits, the same image and the same declaration. It is not a new round. Day 1 was lost to infrastructure: PIA dropped two tunnels, which is class 1 under CR-SPEC-R1 §8, and such a day "is repeated within the attempt, from fresh stores, with the same layout and exits". The repeat costs 1 of the round's 2 repeats (§5, retry budget). After it, 1 is left, and a tunnel loss that comes back after this fix would cost that one too.

**Pins.**
1. **These stay exactly as they are:**
   - Image: `ghcr.io/dvortsis/lodestar-v2@sha256:136e254670ea9f556ee177106b89d9acd0d38d3d6467537d1c6fc1c5a7d7b33a` (revision `ee2224fa5574ab3c41ed2171400b8eeaa8a0c0c9`). Leave the coordinator file's `image` and `commit` alone. A new digest would mean a new round (CR-SPEC-R1 §12), and `up` refuses an image that isn't the declaration's.
   - `declaration.json`: SHA-256 `256d63c1daad3a6a5d11e6b8d87034fd101345d22ae578be31b185ca3872b3a3`. Don't edit it. Its `spec_commit` (8a7ee811) stays as well: the coordinator passes it to the collectors from the declaration.
2. **This one moves:** the checkout the tools run from. Move it to `main` at `6549ae90625024db5b55e4b2a45c67a352febb9d`, which contains #1255 and #1257. Nothing compares the checkout's commit with the declaration. Between 8a7ee811 and this commit, the analyzer and the spec are unchanged. Only the collector's bound, the coordinator, `compose.yaml` and the new tunnel watcher differ, and each leak test copies the new `compose.yaml` into its arm's stack by itself.

**Steps for the owner** (on lodestar-host, as root, from the checkout; `C="python3 infra/fleet/steps/vm/round1-coordinator.py"`):
1. **The checkout.** `git fetch origin main && git checkout --detach 6549ae90625024db5b55e4b2a45c67a352febb9d`. Then check that `git rev-parse HEAD` prints that commit. Write the tool hashes in the run record (§10).
2. **The pins.** Run `sha256sum <round>/declaration.json` and check it matches the SHA-256 above.
3. **Same box, same uplink.** Run `$C identity /root/round1-coordinator.json`. Check that its `host_identity` and `uplink_hash` equal the values in `declaration.json`. If either differs, stop and tell the runner. A changed uplink needs a new comparator (CR-SPEC-R1 §10).
4. **Close day 1 out.** Do this before any store is emptied.
   - Run §7 steps 1–2 for `<round>/r1-a1/day1`: each arm's `segment`, then `host_samples.py assemble`.
   - Then do §7 step 3: copy `<round>` off to a new Unraid share used only for this (for example `lodestar-round1-archive`): on a disk or pool that holds no arm's `/data`, not exported over SMB or NFS, root-owned and mode 0700. Then read it back as §7 step 3 says. Send back only "copied to the archive share", never a path.
   - **Don't run `archive` on day 1 again.** With the new code, it would delete day 1's saved logs, and the round's manifest needs them. Don't read any rates.
5. **Fresh stores.** Empty each arm's `data` and `witness` folders (§6 step 1).
6. **WireGuard tools and kernel WireGuard (Q4).** Run `command -v wg || apt-get install -y wireguard-tools`, then `modprobe wireguard && lsmod | grep -q '^wireguard '`. If the second command fails, stop and tell the runner: the watcher can't read a userspace tunnel.
7. **The watchers' key, once for the round.** Run §3 step 3's `tunnel-watch.py auth-file` line for b, a and c. It never replaces a key that already exists.
8. **The PIA login (Q3).** Place it with §3 step 3's block, at `/root/.lodestar-pia/login.json`. You type it there yourself, and it never goes anywhere else.
9. **New WireGuard files for A and B, and for C too** (C's key has sat idle since 2026-12-02, and PIA may drop idle keys).
   - Make them with `infra/pia-bridge/vm/pia-wireguard.sh <workdir> <stacks>/<arm>/secrets/wg0.conf` (mode 0600), as in the runner's 2026-11-30T15:25Z entry, item 4.
   - **Give each arm the same region it had on day 1** (B on X's, A on Y's, C on Z's), so the exits are day 1's.
   - Then run §3 step 4a, `check-endpoints`.
10. **Pause** the mover and Appdata Backup.
    - Check that no parity check is due.
    - If a backup is due, let it finish first (stage-1 sheet §4.1).
    - Write down the pause times in UTC, and put the paused items' next-run times in the coordinator file's `next_run`.
    - Rule 0 (§2.68) applies from here.
11. **Leak tests before** (§6 step 2), with `D="/root/round1-coordinator.json --day-dir <round>/r1-a1/day1-repeat1"`:
    - B first: `$C leak $D --attempt r1-a1 --day 1 --repeat 1 --arm B --phase before`.
    - Then A and C, each without `--attempt`, `--day` or `--repeat`.
12. **Drill each arm's watcher** (§6 step 2's `check` and `drill` block, with `<day dir>` = `<round>/r1-a1/day1-repeat1`). Each must end with a line starting `OK:`. If one doesn't, stop and tell the runner.
13. **Exits and start gates:** run `$C bring-up $D`, then `$C check-start $D` (§6 steps 3–4). If `bring-up` refuses a `tunnel_target`, stop and tell the runner. A new key may have moved the gateway.
14. **Start**, in this order:
    1. `$C up $D`, then `$C collect $D` (§6 steps 5–6).
    2. Right away, one tunnel watcher per arm (§6 step 6's `tmux` block).
    3. The watch: `tmux new -d -s round1-day1-repeat1 "$C watch $D"` (§6 step 7).
    4. Claim each instance (§6 step 8).
15. **During the day,** touch nothing (§6 step 9). Use the "If something goes wrong" table, the watcher row included.
    - R2 (owner): a tunnel the watcher brings back within 30 s isn't counted as a tunnel gap.
    - Report any `restore_failed` or `gave_up` at once.
16. **At the end:**
    1. §6 step 10: no `tunnel-<arm>` session left, the leak tests after, then `$C archive $D`.
    2. Then §6 step 11: restore the mover and Appdata Backup, and confirm the restore worked.
    3. Then §7 steps 1–3 for the repeat.
    4. Then wait for the runner's go before the exit swap and day 2.

**Send back** (results and refusals only; never an address, server name, key or login):
- after step 1: the `git rev-parse HEAD` line;
- after step 3: "identity matches", or the line that differs;
- after step 4: each day-1 segment's verdict line, any hour under 98 % from `assemble`, and the time the copy-off was read back;
- the `check-endpoints` line and the pause times;
- each leak test's `ok`/`fail` line, each `OK:` line, and the `bring-up` and `check-start` lines;
- the `up` time, the `collect` line and the claim times;
- at the end: `shutdown_utc`, the after-test lines, the `archive` line, the restore time, and the read-back of the copy-off.

**Booking.**
- **Earliest:** the first leak test (step 11) from 2026-12-05T19:30Z, once steps 1–10 are done.
  - The comparator's spacing has long passed, and no window is open.
  - The night rule doesn't bar the crawl: it's a soak, not a CPU load test (§2.89, 11:03Z).
  - The arms start about 30–45 min after the first leak test. The day ends about 25 h after `up`.
- **What the owner confirms:** a start time, and that they'll be at the box twice:
  - from step 1 until the claims, about 2 h;
  - for step 16, about 25 h later.
- **The runner recommends** starting step 11 between 15:00Z and 02:00Z, so that both stretches fall outside the owner's night hours (06:00Z–15:00Z).
  - If this reaches the owner only at the 2026-12-06T05:13Z check-in, the next such slot opens at 2026-12-06T15:00Z.
- **The VM stays off the shared line** from step 11 until the repeat's after-tests end. VM task 13, the import pilot and Windows task 3 come after day 2, as before.

Reply needed: the owner's start time, then the outputs above.
