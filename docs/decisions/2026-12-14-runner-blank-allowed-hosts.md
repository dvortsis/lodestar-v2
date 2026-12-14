# Blank allowed-hosts variable decisions (#1483)

- **A blank `LODESTAR_HTTP_ALLOWED_HOSTS` counts as unset** (runner, 2026-12-14). A value that is empty or only spaces leaves `config.toml`'s `http.allowed_hosts` in place, and the setting isn't recorded as coming from the environment (`Layers::env`). This refines `2026-12-14-X-sec-cr-api.md`, where the variable replaces the file's list: a variable with a value still does. It follows `LODESTAR_WATCH_DIR` (`2026-11-24-X-watch-env.md`), and it matters for a container template's empty field (#1482).
- **Not a §2.19 flag:** the names accepted are the built-in ones plus those the operator wrote in the file; a blank variable never listed a name.
