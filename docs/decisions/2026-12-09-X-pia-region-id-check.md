# X-pia-region-id-check decisions

`infra/dev-vm/pia-login.sh` offered any US WireGuard region whose id was a string, though the fleet's reviewed step (`infra/pia-bridge/vm/pia-wireguard.sh`) refuses most strings as a region id (#1370's review, runner records r49). A region with such an id was offered, could become the default, and then the step refused it with exit 10, so the run failed although good regions were in the list. This slice checks the id by the step's own rule. It follows `2026-12-08-X-pia-login-case.md`, which did the same for the server name, and changes nothing that file decided.

## The region-id rule is the step's
- **The rule:** the step reads the id and requires `[[ $region =~ ^[a-z0-9_-]{1,64}$ ]]` under `export LC_ALL=C`, or it exits 10. So an id is 1-64 bytes of ASCII lower-case letters, digits, `_` and `-`, and nothing else: no capitals, dot, space, slash, control character or non-ASCII letter.
- **Copied into jq as `test("\\A[a-z0-9_-]{1,64}\\z")`,** beside the existing `type == "string"` check in `us_wg_regions()`. `\A` and `\z` stand for bash's `^` and `$`: jq's `$` also matches before a final newline. jq's `[a-z]` is a code-point range, so it is ASCII only, as the step's is under `LC_ALL=C`.
- **One difference, stricter on purpose:** the step reads its region file with `$(<...)`, which drops trailing newlines, so it would take `us_x\n` as `us_x` and look up a different region. jq's `\z` refuses such an id outright.
- **What a malformed region does now:** it's skipped alone, like a region whose server name fails the step's check. The other regions are still offered, and the default (a New York or New Jersey region, else the first id) is picked among them. Every other part of the selection is as it was: US, WireGuard servers, not offline, no port forwarding, the server-name check, and `@tsv` one line per region. An id that passes the rule holds no tab, newline or backslash, so `@tsv` now prints it unchanged.
- **A list jq can't read still gives no region,** and the script stops with "no US WireGuard region found" (exit 3), as before. That includes a region whose `servers` isn't an object, since jq stops on it. This slice only changes how ids are checked.

## A region given by hand must be exactly an offered one
- **Before:** a region from the command line, or from `/root/.lodestar-pia/region` with `--rekey`, was checked with `printf ... | grep -qx -- "$region"`. grep reads it as a pattern, so `us_.*` or `us_[a-z]*` matched an offered id and was accepted, and an id holding a newline matched if either line did. The step then refused it (exit 10), so nothing reached PIA, but the script's own check let it through.
- **Now:** `region_offered()` compares the id with each offered id as a plain string. Since every offered id passes the step's rule, an id the step would refuse is never accepted, whether it came from the list, the command line or the kept store.

## Left as it is
- **Duplicate ids:** the step looks up the first region with the id; `us_wg_regions()` checks each region on its own. If PIA ever listed one id twice, the script could offer it on the strength of a later entry. The step still checks the entry it uses, so this can only fail closed. Not changed here.

## Tests
`infra/dev-vm/tests/test_pia_login.py`, on local server lists: no network, no root.
- `test_one_malformed_us_region_leaves_the_good_ones_offered`: each refused id, set among two good regions, leaves both good ones offered.
- `test_ids_the_step_refuses_are_skipped`: a list of good and refused ids (NUL and trailing newlines included) offers exactly the good ones.
- `test_the_id_rule_agrees_with_the_step_on_every_id`: the step's pattern, taken from its own text and run in bash under `LC_ALL=C`, is the oracle; the script offers an id exactly when the step accepts it.
- `test_the_check_is_the_steps_own` now also ties the region-id rule: the step's pattern must be `^[a-z0-9_-]{1,64}$` with `LC_ALL=C`, and the jq filter must hold the same class and length between `\A` and `\z`, so a change on either side fails it.
- `test_a_hostile_region_id_adds_no_region` replaces the test that an id with a tab or newline stayed on one line: such an id is now skipped.
- `test_a_region_given_by_hand_must_be_exactly_an_offered_one`: patterns, prefixes, other cases and second lines are refused.
