# X-workers-say-so decisions

The Workers screen, its files and one settings help say what is so (from the check of the user guide, M8-DOC-3b-1).

- **A drained worker that is offline shows as Drained, with Resume.** A drain stands until it's resumed: the worker stops again each time it starts, so a container that restarts by itself went round for ever with no button to end it. The API's `Worker` has `drained` for it. What a drain does is unchanged.
- **The download and upload limits are off the screen.** Nothing applies them: neither the DHT nor the fetches count bytes, on a worker or on the main node. Building that is a slice of its own. The API refuses a request that sets `down_kbps` or `up_kbps` (422, not supported yet). A value saved earlier stays readable and changes nothing. No release has shown the page that sent them.
- **A quarantine names its reason,** a failed spot check included.
- **"Allow workers" is no switch on any screen.** The Compose files, the Unraid templates and the API's refusal now say `enabled = true` under `[cluster]` in `config.toml`. The log texts, the metrics' help and the API's descriptions no longer use the name.
- **The tracker intervals' help** says that they space the requests to one tracker.
