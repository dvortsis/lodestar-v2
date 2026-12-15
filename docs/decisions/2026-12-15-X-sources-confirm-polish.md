# X-sources-confirm-polish decisions (#1489)

Polish from the review of #1475 (`2026-12-14-X-sec-S3-01-08.md`): source settings confirmation. Ruled by the runner, 2026-12-15.

## One password check for storing and turning on
- **`PATCH /sources/{id}/credentials` takes an optional `"enabled": true`.** With it, the route checks the admin password once, before anything is written: `428 confirm_required` without it and `401` when it's wrong, and then nothing is stored or turned on. It then stores the values and turns the source on, as `PATCH /sources/{id}` with `"enabled": true` and the password would. Only `true` turns it on; `null` is the same as leaving it out, and anything else is `400 invalid_credentials`, as a malformed body already is. Reason: the Account dialog sent the password twice for one confirmation (once to store, once to turn on), so one action spent two tries of the password's rate limit. One check still covers both writes, and the enable inside this route is reachable only after that check passes in the same request.
- **A refusal to turn the source on after a value was stored carries `"reason": "credentials_saved"`** on its error (in this version, the consent gate's `400 invalid_setting` for every Account source). The values stay stored. A request that stored no value (an enable alone, or one that only removes) gets the refusal without it, and every refusal before the store changed nothing and carries no `reason`. The field is additive: the error envelope already had an optional `reason`, and no ops route used it. The route's OpenAPI description lists it. The dialog uses it to keep the "Your details were saved" note, and reloads the list.
- **The Account dialog** sends one combined request when values were typed, and takes its reply as the row. With nothing typed (every credential already stored), it sends the enable alone with the password, as before. Removing a credential still needs no password.

## A narrower account lookup
- **`OpsApi::source_consent(id)`** answers one source's consent class. The default reads `sources()`, so test doubles needn't change. Lodestar's `Ops` answers from the running sources' manifests in memory: no store lock, no secrets read, no blocking task. The `PATCH /sources/{id}` route's account check (`is_account`) uses it. A test holds its answers to the full list's for every id; that it reads less (no store lock) is by construction and not tested.

## Not done
- **The guide's password note** (`docs/user/08-*`) waits for the Prowlarr source's how-to, which isn't on `main`. §8.6 still says the account source can't be turned on yet.

## Tests
- `crates/api/tests/ops.rs`:
  - `store_and_enable_take_one_check`: no password, a wrong one, and an enable alone each write nothing. Then four store-and-enable requests in a row all pass on the four tries left of the burst of 5, which two checks per request couldn't.
  - `a_refused_enable_after_the_store_says_so`: the `reason`, and the values stay stored; no `reason` when nothing was stored.
  - `a_mixed_credential_save`: one request that stores one value and removes another.
- `crates/api/src/ops.rs`: `tests::a_malformed_credentials_body_is_refused_without_quoting_it` covers `enabled` values other than `true`.
- `crates/lodestar/src/ops/tests.rs`:
  - `source_consent_names_each_class`: each class, and the same answer as `sources()` for every id;
  - `account_credentials_and_enable_share_one_check`, end to end through the real consent gate.
- `web/src/lib/features/sources/dialogs.test.ts`: one request carrying the password and `enabled`; the saved note after a refusal that follows the store, and after a pre-store refusal none, with "Nothing was changed" kept; the reply taken as the row; the enable alone when nothing is typed.
- `web/e2e/settings-sources-account.keyboard.test.ts`: one credentials request, no separate enable.
