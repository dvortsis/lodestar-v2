# X-vpn-bind-ui decisions (PR pending)

Slice B of X-vpn-bind (`2026-11-28-X-vpn-bind.md`, #1167). Owner §2.85 (D8): the VPN is optional and works with any provider. This slice adds the Settings field for slice A's `dht.interface`, and shows "VPN down" where the crawl's state shows.

## The field: `crawler.interface` (runner, step 0)

- **Settings → Crawler, group "VPN"**, label "VPN interface". It maps to `dht.interface`, is restart-required ("Applies after restart"), and is empty by default, meaning any route. Empty saved is any route too, as unset is. It's a string, not nullable: null resets it, as for every field.
- **Search keywords:** vpn, network, interface, wireguard, openvpn, tun, wg0, leak (runner: "network" and "interface" so search finds it from either word).
- **One rule, not two:** `config::crawl_interface_name` is the rule `config.toml`'s load already applied (`Interface::parse` plus the Windows refusal), pulled out so `Crawler::check` calls the same function. The server is the authority; the form shows its message.
- **Windows: a set value is refused at save** with "Not available on Windows yet: …" until X-vpn-bind-win. The help says so on every platform, so the schema needs no platform hint. Tested portably (`check_interface(_, true)`) and through the real PATCH on Windows (`cfg(windows)`).
- **A specific `dht.bind` address in `config.toml` refuses the save** (runner, Q1). Settings has no field for that address, so a new `Section::check_config(&self, field, &Config)` hook (default Ok) checks a save against the configuration the server started from. Without it, the save would pass and the next start would fail.

## Fail closed at load (runner, Q1)

- **A saved value that fails its check at load is kept and applied, not skipped** (`Field::fail_closed`). The settings registry's rule elsewhere is to skip an invalid saved value with a warning; for this field that would crawl by any route. Cases: a hand edit, a later rule change, data moved to Windows, or `config.toml` changed to a specific `dht.bind` after the save.
- The start then fails through slice A's own check (`Dht::crawl_interface`). Each of its refusals now ends by naming `lodestar settings reset crawler.interface`, since the value may be the app's and the UI can't be reached while the server won't start.
- **No new log event or reason value:** the start error says it all, and `golden/logs_catalog.txt` is untouched.
- **A saved value that isn't even a string** (a hand edit, or not JSON) is replaced by the field's poison, `/`, rather than skipped (self-review: skipping it would crawl by any route). `/` is never an interface name, so the start fails the same way, naming the reset command.

- **Importing on Windows:** an export from another platform that carries `crawler.interface` refuses the whole import on Windows with the Windows message. That's the same fail-closed rule; the import is all or nothing.
- **Insights while the VPN is down:**
  - The health sentence and the stale banner say "VPN down" rather than "paused".
  - On a first start with the VPN down, the starting scene shows rather than the paused scene.
  - The overview refetches `GET /crawler` when the stream's hold changes, not on every held frame: the frame's `paused` is the pause applied, and `GET /crawler`'s is the person's own (self-review).

- **The help says "crawling stops", not "pauses"** (runner, review of #1191): the glossary keeps "Paused" for the person's own pause. A sentence saying that until the next restart crawling keeps its current connection was tried and left out (runner, review of #1191: only if it fit). It cost 53 B over the Settings messages grant and 6 B over Settings section. The field's "Applies after restart" status line already says when it takes effect.

## What it doesn't cover (brief step 4)

- **A note shows only while a value is set:** "The torrent cache and other sources don't use this: each has its own network setting in Sources." This is the security review's info finding on slice A's "Not crawl traffic" list.
  - The torrent cache is itself a source plugin (`sources.config.torrent_cache`, `torrent_cache.rs`), and its traffic goes through its own network setting in Sources (SRC-5). So the sentence is true for both (runner, after the self-review; the earlier "Set each source's own route" read as if the cache had none).
  - The note joins the field's help while a value is set, so it's read with the control through the help's `aria-describedby` (runner, after the self-review). A separate described-by id cost about 80 B on every settings screen; this costs less than the earlier separate line did. The existing field note (`f.note`, the merge's "locked" note) isn't described by its control, which is the same gap: a follow-up for the runner to queue.
- It's a message convention, not a schema key: `settings.<section>.<field>.set_note`, added to the help of any field whose value isn't empty or off (`fieldSetNote`). No other field has one.
- **Companions don't follow this setting: a gap against owner §1.7.2.** §1.7.2 says "Companion traffic follows the VPN settings".
  - Nothing in `crates/companions` reads `crawler.interface` or `dht.interface`.
  - A companion's traffic is routed by its own network setting instead: on Docker and Unraid, a generated service can join gluetun's network (`NetworkMode`, `compose.rs`), and gluetun's post-rules keep it off the normal route when the tunnel drops (X-gluetun-leak).
  - So with a VPN interface set, a companion such as qBittorrent or Prowlarr isn't limited to it unless it's routed through gluetun.
  - Not widened here (runner). The runner queues the fix, and the help doesn't claim companions are covered.
- **The remote-worker limit isn't in the help** (runner, Q3). Fields have no Learn more, so it's left to D-vpn-guide; the worker's own start error already says why.

## "VPN down" (glossary `vpn_down`)

- **Insights Overview:** while `GET /crawler` has `state: "vpn_down"`, the crawler row says "VPN down: {reason}. Crawling stopped to keep your traffic on the VPN, and resumes on its own.", with the interface's name and the reason in plain words. An unknown or missing reason code reads "{interface} can't be used". The Pause/Resume button stays the user's own pause.
- **The paused scene is left out while the VPN is down.** Insights' `kpi.health` reads `paused` then, and that scene says "Resume to start discovering again", which can't help when the person didn't pause. The context-bar line says why instead, once.
- **It reads as protection, not an error:** the pause icon and the normal text colour, never the error or warning tone.
- **Status pill** (runner, Q2): "VPN down", with the searchable count and an announced explanation: "Crawling stopped to keep your traffic on the VPN. It resumes on its own when the VPN is back."
  - It ranks above "Paused". A pending restart still wins over it, as it does over a pause. It uses the pause icon and no new shell import.
  - It reads the new `/events` `crawler` field `vpn_down`: the reason code as an enum (`missing`, `down`, `no_address`, `bind_failed`, `unsupported`).
  - The field is left out while the interface is up or none is set, so every other install's frame is unchanged. An unknown code from a newer pipeline reads as `down`.
  - `/events` requires a session (`auth::protected`), and the field never carries the interface's name. The name shows only through `GET /crawler`, which is authenticated too.
- **Reasons:**
  - missing: "{interface} isn't there"
  - down: "{interface} is down"
  - no_address: "{interface} has no address yet"
  - bind_failed: "Lodestar can't attach to {interface}. This usually needs Linux 5.7 or later"
  - unsupported: "this system can't limit crawling to one interface"

## zh

- Every new zh string is machine-drafted, as the glossary marks them (`vpn_down`, `crawl_interface`: TBD; machine-drafted).

## Size budgets (runner, §2.26)

Measured with `npm run size:ci` on main at 02c5949f and on this branch, in gzip bytes. Each limit is raised to the measured size, rounded up to the next 0.01 KB. The shell and first-load entries are unchanged, and so is `pipeline`. Every entry below is lazy or a screen's first view. The text is the user's protection, so the six plain reasons and the help stay as trimmed (runner).

| Entry                                                                        | Before                                     | After                                      | Limit                                    | Why                                                                                                                                                                                                             |
| ---------------------------------------------------------------------------- | ------------------------------------------ | ------------------------------------------ | ---------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Settings section                                                             | 32,540                                     | 33,132                                     | 32.55 → 33.14 KB                         | The field's label, help, set note and keywords (en, zh), and the set note in SettingField                                                                                                                       |
| Settings messages                                                            | 4,800                                      | 5,299                                      | 4.8 → 5.3 KB                             | The same strings                                                                                                                                                                                                |
| Settings upload watch part                                                   | 25,220                                     | 25,327                                     | 25.22 → 25.33 KB                         | SettingField's set note                                                                                                                                                                                         |
| Settings Notifications, Insights, Language, Logging and Integrations screens | 45,870 / 45,660 / 45,430 / 45,060 / 45,040 | 45,982 / 45,775 / 45,539 / 45,169 / 45,150 | 45.99 / 45.78 / 45.54 / 45.17 / 45.15 KB | SettingField's set note                                                                                                                                                                                         |
| Insights overview                                                            | 48,510                                     | 49,244                                     | 48.512 → 49.25 KB                        | The VPN-down line, six reasons (en, zh) and `vpn.ts` (49,103 B, 49.11 KB); then the VPN-down health sentence and stale banner (en, zh) and the hold-aware refetch, from the self-review. Flagged grant (runner) |
| Insights stage pages                                                         | 30,850                                     | 30,856                                     | 30.85 → 30.86 KB                         | Shared-chunk drift                                                                                                                                                                                              |
| Wizard steps                                                                 | 55,450                                     | 55,542                                     | 55.488 → 55.55 KB                        | SettingField's set note                                                                                                                                                                                         |
| Search results (lazy)                                                        | 44,634 (main with X-row-rail)              | 44,648                                     | unchanged at X-row-rail's 44,672 B       | `pillState`'s vpn_down branch in `shell/status.ts`, which this chunk carries (+14 B). It fits under X-row-rail's limit, so the runner's earlier grant (44,416 → 44,480 B) was superseded and not used           |
