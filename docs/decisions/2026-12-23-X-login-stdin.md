# X-login-stdin decisions

`lodestar import egress set … --login-file -` reads a login piped in whichever user made the pipe and whichever user Lodestar runs as. This file replaces the two points under "Standard input (`--login-file -`)" in `2026-12-18-X-importer-proxy-login.md`.

## What was wrong
- **Unix opened `/dev/stdin` by name.** On Linux that opens the pipe again and checks this user's right to it. A pipe belongs to whoever made it. The Docker image starts as root and drops to `PUID` first, so by then the pipe `docker run -i` made was another user's, and the login was refused: "the login can't be read from standard input". The import guide recommends exactly that pipe for a one-off container.

## What the code does
- **It reads the descriptor it was given** (on Windows, the handle), through a copy: `Stdin`'s `try_clone_to_owned`, which needs no `unsafe`. The copy is a `File` of its own.
- **No unzeroed buffer sits in between, now on Windows too.** The old Windows path read through `std::io::stdin`, whose buffer isn't zeroed. The 1 KiB limit and the zeroed read buffer are unchanged.
- **A terminal is refused on every system.** Windows used to wait there for a typed login without a word, and show it as it was typed.
- **A terminal it can't see gets a word.** With `docker run -i` (or `docker exec -i`, or `ssh` without a terminal) and nothing piped in, standard input looks like a pipe nobody has written to, and what's typed shows on the user's own screen. The command can't tell the two apart. After 2 s without the whole login it says it's waiting, and what to press if nothing was piped in: Ctrl-C, or Ctrl-D in Docker. In a container the command is process 1 and has no handler for Ctrl-C's signal, so Linux drops it; Ctrl-D ends the input, and the empty login is refused. A login piped in at once prints nothing extra, and one that comes late is still taken.
- **Standard input that's neither a terminal nor a login** (`docker run` without `-i`, or `/dev/null`) says the login must be two lines, where Unix used to call it a terminal.

## Other readers of standard input
Checked; none opens it by name, so none has this fault. None is changed.
- `lodestar worker --token-file -` reads the join token through `std::io::stdin`, which works with any pipe. At a terminal it says what to do. Its token passes through that buffer unzeroed.
- The `yes` questions of `rollback`, `import remove` and the pair-records command, the update helpers' hand-over, the supervisor's lifeline (`update/probation.rs`) and the Windows service read no login.
- **A path that names standard input,** such as `--login-file /dev/stdin` or `--password-file /dev/stdin`, is still opened by name, as any path is, and has the old fault. `--login-file -` is the form to use; `--password-file` has none.

## Tests
- `crates/lodestar/tests/import_login_stdin.rs`, the real binary:
  - `a_pipe_another_user_made_is_read` (Linux): the pipe has every permission taken off, so an ordinary user can't open it again, its owner included. Run as root, the command drops to 65532 first, as in Docker. It needs no root, so nothing is skipped in CI, and it fails on the old code either way.
  - `a_piped_login_is_saved_with_or_without_a_last_line_end`: and nothing is said about waiting.
  - `what_isnt_a_login_is_refused_and_not_quoted`: empty, one line, a password over 255 bytes, and no input at all.
  - `a_login_over_the_limit_is_refused_without_reading_on`: the pipe stays open.
  - `a_silent_pipe_gets_a_word_and_a_late_login_is_taken`
  - `a_terminal_is_refused` (Linux, through `script`)
- **Not tested: a Windows terminal.** The same check covers it, but no test opens one, and it wasn't tried by hand.
- **By hand (2026-12-23Z):**
  - `docker run -i` with a piped login, in a small image with the production image's start (root, then 65532): refused before the change, saved after it. It wasn't the production image itself, whose binary is a musl build.
