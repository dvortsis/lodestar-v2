# X-upd-notice-owners decisions

Runner records r29 asked for the Updates screen to explain a Windows update the update helper refused with `owners_unconfirmed` (introduced by X-sec-S5-11-12, `2026-11-29-X-sec-S5-11-12.md`). Until now `GET /updates` reported that refusal as `install_failed`, whose words point at `msiexec.log` and a manual MSI install, though `msiexec` never ran. The builder, acting as runner, rescoped the slice at step 0 to include the server side (§2.26, §2.19); the answers below are the runner's.

## The notice
- **A new notice code, `install_refused_owners`** (runner). `status()` in `update/windows/check.rs` reports it instead of `install_failed` when the helper's last answer, for a version newer than the running one, is its refusal with the code `owners_unconfirmed`: `refused` from the run itself, or `copy_refused` from its copy (`refused_for_owners`). No new status field: `notices: string[]` gains one documented value (`crates/api/src/dto/updates.rs`, `openapi.json`, `schema.d.ts`). An older version's answer, and every other refusal, keep the notices they had.
- **The copy's refusal keeps its code** (runner). The helper's answer for `Outcome::CopyRefused` had no `code`; it now carries `owners_unconfirmed` when that is why the copy refused, so the service can tell it apart. Other copy refusals still answer with no code. Display only, as every answer is: nothing reads it back to decide an install or a rollback.
- **No change to when the helper refuses,** what it writes to the Event Log, or the update history (a refusal still records no entry).

## The words (en and zh)
- **Grounded in what the code does, nothing more** (runner). Nothing was installed or changed (`msiexec` never ran, and the helper starts the service again); before it installs, Lodestar makes sure nothing still runs under the service's Windows account, and it couldn't confirm which account owns some running programs, so it stopped; **Install now** tries again; if it keeps happening, Event Viewer's **Windows Logs → Application** holds the Error from the source **Lodestar update helper**, event ID 900 (`ERROR_EVENT`), that gives the count (on the copy path a second Error, written when the next run finds the copy's refusal, names the refusal without the count, so the words say "an Error … that says how many"). No restart or other step the code doesn't take is suggested.
- **Its place in the list** is after the two blocked-install notices (`NOTICE_ORDER`), with the other answers from the helper. It shows as the other notices do: a warning banner with its icon and the spoken "Warning", as status text (`role="status"`), never colour alone.

## Tests
- `check::tests::a_refusal_for_unconfirmed_owners_has_its_own_notice`: both answers give the new notice and not `install_failed`; other refusals and the same code on another outcome keep `install_failed`; an older version gives neither.
- `helper::tests::a_copy_refusal_for_unconfirmed_owners_keeps_its_code`: the copy path's answer carries the code, and another copy refusal still carries none. `owners_that_cant_be_confirmed_block_the_install_and_say_so` now also checks the direct path's answer.
- `updates.test.ts`: the notice's order, its English words and status role, and its Chinese words.
