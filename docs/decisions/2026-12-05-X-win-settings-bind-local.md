# X-win-settings-bind-local decisions

- **On Windows, every hand-run command's config has the web UI on this PC only by default** (`cli::load_config`, `Config::local_only_by_default`; architecture §11). `lodestar settings` now reports and saves against the same effective `http.bind` that a hand-run `serve` binds. `config.toml`'s `http.bind` and `LODESTAR_HTTP_BIND` still win, exactly as on the serve path.
- **Not when the MSI's executable takes the service's view** (no `LODESTAR_DATA_DIR`, with or without `--config`): the service doesn't apply the local-only default either, so the settings CLI keeps reporting the service's own address there.
- **`LODESTAR_DATA_DIR` pointing at the service's folder is a hand-run view:** `settings` then reports `127.0.0.1:8090` (no `http.bind` set), as a hand-run `serve` on that folder binds, not the SCM service's `0.0.0.0:8090`. The brief asks for agreement with the serve path.
- **The SCM-started service is unchanged:** it loads its config in `windows::service`, never through `load_config`.
- **`main.rs`'s own call for `serve` and `healthcheck` is now redundant but harmless** (the default is idempotent). Removing it is optional cleanup for a slice that owns `main.rs`.
