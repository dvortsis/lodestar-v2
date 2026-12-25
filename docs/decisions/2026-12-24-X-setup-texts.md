# X-setup-texts decisions

From the check of the user guide against the code (M8-DOC-3a-1). Texts that people read while they set Lodestar up said things that aren't so.

- **The Unraid templates change in their descriptions only.** No port, path, default or field changes.
  - **Cluster (TCP)** says that it comes with 1.0. **Companion files** says what Lodestar saves there: one file, gluetun's post-rules.
  - **DHT / peers** and the worker's **DHT** no longer advise forwarding the port. They say that it isn't needed, that it gives better reach and that it opens the port to the internet. Other nodes see your IP address either way, unless you use a VPN. `docs/operations.md` says the same.
  - The Compose files, `packaging/docker/README.md` and the Linux package's `README.txt` no longer advise forwarding it either (the runner added them). Only comments and prose change there.
  - The worker's **Intensity** says that a worker doesn't use it: the main Lodestar sets each worker's intensity.
  - **Intensity** says that the app can't change the setting while the field has a value.
- **The worker template requires Lodestar v1.0,** not v0.6: the 0.6 releases leave workers out. `packaging/unraid/validate.py` holds the same minimum, so a template pinned to an older release fails its check. The next release from `main` is 1.0, and any further 0.6.x comes from its own release line.
- **An empty `LODESTAR_INTENSITY` counts as not set.** It stopped the start before, so nobody can depend on it. The app's own setting then applies, which gives Unraid users a way to choose it in the app. `LODESTAR_WATCH_DIR`, `LODESTAR_HTTP_ALLOWED_HOSTS` and `LODESTAR_DATA_DIR` already work this way.
- **An empty `LODESTAR_DHT_PORT` counts as not set** in the same way (the gluetun template's **DHT port**). The template still sends its own number, 6881.
- **An empty `LODESTAR_EXIT_ON_NETWORK_LOSS` still stops the start** (the gluetun template's **Restart with gluetun**). Not set would mean off, and Lodestar would then stay without a network after gluetun restarts. The message now says to use true or false.
- **The setup wizard no longer says how many rule packs there are.** It said five, and there are six. It says that they're on by default in a new install, since an updated install keeps its own choices.
- **The note under VPN interface** said that each source has its own network setting in Sources. The app has no such control. It says now that the torrent cache, other sources and notifications take the computer's usual route.
