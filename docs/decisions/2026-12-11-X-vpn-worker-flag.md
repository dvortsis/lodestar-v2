# X-vpn-worker-flag decisions

Follow-up from X-vpn-bind-worker (`2026-12-11-X-vpn-bind-worker.md`, #1407), whose "No command-line flag yet" it closes, under owner §2.85 (D8). `lodestar worker --interface <name>` limits the worker's crawl to one network interface, as `LODESTAR_DHT_INTERFACE` and `dht.interface` already do. The guard, the pin, the hold and the pause are X-vpn-bind-worker's, unchanged: the flag only chooses the name they get.

## The flag
- **`--interface <NAME>`**, such as `wg0` or `tun0` (on Windows the adapter's name). Read at start only, like the variable.
- **Precedence: the flag, then `LODESTAR_DHT_INTERFACE`, then `dht.interface` in the worker's `config.toml`.** A flag is the most specific way to say it, for one run, and the variable already wins over the file. `--help` says so in its VPN interface note, and the flag's own line says it wins.
- **The same validation as the variable and the file** (`crawl_interface`): the platform's name rule (`config::crawl_interface_name`), never trimmed into a valid name, and only `0.0.0.0` or `[::]` in `dht.bind` with an interface (`config::bind_allows_interface`). A bad value fails the start naming `--interface`, before a join, so a one-time token isn't spent on a worker that can't run.
- **An empty or blank flag refuses the start, unlike the variable.** The variable reads blank as unset because container templates carry empty fields; nobody types `--interface ""` meaning "any route". It doesn't fall back to the variable or the file either: the person said which interface and the value is missing, so starting by another source (or by any route) would not be what they asked for (fail closed). The message says to give a name or leave the flag out.
- **A value that isn't valid Unicode refuses at parse time:** the field is a `String`, so clap rejects it before the worker starts (status 2), never reading it as unset.
- **An undecodable `LODESTAR_DHT_INTERFACE` still refuses the start with the flag given,** though the flag would win: `process_env` is unchanged (no change to the fail-closed rules), and a broken variable on a worker is worth fixing either way.
- **`--rotate-key` and `--join-only` refuse `--interface`** (clap `conflicts_with`): neither crawls, so a flag they would ignore is a mistake. For `--join-only` it would also mislead: nothing saves the flag, so the runs after the join (the Windows service's among them) would crawl by any route while the person believed the interface was set at join time. The variable and the file still apply there as before, since they stay set for the later runs.
- **The worker says when the flag wins over a set source:** `LODESTAR_DHT_INTERFACE is ignored: --interface was given, and it wins.`, and the same for `dht.interface in config.toml`, each only when that source is set (non-blank), as `plan` says when a token file wins over `LODESTAR_TOKEN`. The lines name the source, never a value. A flag in a start script then never replaces a container's setting without a word.
- **The flag doesn't rescue a bad `dht.interface` in the file:** `Config::load` checks the file's value for every command before the worker reads its arguments, so a bad file value refuses the start even with the flag given (fail closed). That check, and its message, are `config.rs`'s and unchanged here.

## The Windows service's worker: the variable or `config.toml`, not the flag
- The service runs only a plain `lodestar worker` command line (`windows::service::service_command`, WK-18s): one with any flag isn't a service start, so `worker --interface wg0` runs as an ordinary console command and never as the service. Its `WorkerArgs` pattern and the service's own `WorkerArgs` gain `interface: None` and nothing else.
- So a Windows service worker sets `LODESTAR_DHT_INTERFACE` in the service's environment or `interface` under `[dht]` in its `config.toml`, as X-vpn-bind-worker already allows. Letting the service carry the flag would mean the installer writing it into the service's command line and the service accepting a flagged command line, which is the installer's and service's to decide, not this slice's. `--help` says the service's worker takes the variable or `config.toml`.

## Owns
- `cli/worker.rs` (the flag, precedence, refusal, help, tests), `WorkerArgs` literals only in `cli/mod.rs` and `windows/service.rs`, this file, and this slice's `runner/slices.yaml` entry and `runner/dashboard.yaml` placement.

## Tests (`cli/worker.rs`)
- `the_interface_flag_wins_over_the_variable_and_the_file`: the flag over the variable, over the file and over both; a blank variable under it changes nothing; without it the order is as before.
- `a_blank_or_bad_interface_flag_refuses_the_start`: empty, a space and a tab refuse with the blank message, with and without the variable and the file set; a control character, a leading space and a too-long name (outside Windows) and a specific `dht.bind` fail naming `--interface`.
- `the_interface_flag_parses_and_refuses_what_it_cant_use`: `--interface wg0` parses, with `--join` and `--token-file` too; `--interface` with no value, `--rotate-key --interface wg0`, `--join-only --interface wg0` and a value that isn't valid Unicode (non-UTF-8 bytes on Unix, an unpaired surrogate on Windows) fail to parse.
- `the_interface_flag_says_what_it_overrides`: one line for a set variable, one for a set file, both for both; none without the flag, or with the others unset or blank; neither names a value.
- `a_blank_interface_flag_refuses_before_the_join`: through `run_with`, a blank flag with `--join` and a missing token file fails with the blank message, before the token is read and with nothing joined.
- `a_service_worker_takes_no_interface_flag`: `worker` is the service's worker role; `worker --interface wg0` isn't a service command line.
- `the_help_names_the_crawl_interface` also checks `--interface <NAME>`, the precedence sentence and the Windows service sentence.
- The existing tests (`the_crawl_interface_comes_from_the_variable_or_the_file`, `a_bad_crawl_interface_fails_the_start`, `an_undecodable_crawl_interface_refuses_the_start`) still pass unchanged apart from the new argument.

## Follow-ups
- **D-vpn-guide** can name the flag beside the variable, with the precedence above and the Windows service's rule.
- **`docs/operations.md`** (not this slice's): its `worker` row and its `LODESTAR_DHT_INTERFACE` row can name `--interface`, the precedence and the Windows service's rule; the runner schedules it, with D-vpn-guide or on its own.
- **The bad-file message** (`config.rs`, pre-existing): for a bad `dht.interface` it suggests `lodestar settings reset crawler.interface`, which does nothing for a remote worker's folder. Worth a worker-specific wording in a slice that owns `config.rs`.
