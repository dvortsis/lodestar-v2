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
- A saved value that isn't even a string is still skipped: the section can't be built from it. Only a hand edit of the database can make one; the app only saves strings.

## What it doesn't cover (brief step 4)
- **A note shows only while a value is set:** "The torrent cache and source plugins don't use this. Set each source's own route in Sources." This is the security review's info finding on slice A's "Not crawl traffic" list.
- It's a message convention, not a schema key: `settings.<section>.<field>.set_note`, shown under any field whose value isn't empty or off (`fieldSetNote`). No other field has one.
- **The remote-worker limit isn't in the help** (runner, Q3). Fields have no Learn more, so it's left to D-vpn-guide; the worker's own start error already says why.

## "VPN down" (glossary `vpn_down`)
- **Insights Overview:** while `GET /crawler` has `state: "vpn_down"`, the crawler row says "VPN down: {reason}. Crawling stopped to keep your traffic on the VPN, and resumes on its own.", with the interface's name and the reason in plain words. An unknown or missing reason code reads "{interface} can't be used". The Pause/Resume button stays the user's own pause.
- **The paused scene is left out while the VPN is down.** Insights' `kpi.health` reads `paused` then, and that scene says "Resume to start discovering again", which can't help when the person didn't pause. The context-bar line says why instead, once.
- **It reads as protection, not an error:** the pause icon and the normal text colour, never the error or warning tone.
- **Status pill:** pending `CrawlerEvent.vpn_down` (runner, Q2, sequenced after X-healthz-count-async).
- **Reasons:**
  - missing: "{interface} isn't there"
  - down: "{interface} is down"
  - no_address: "{interface} has no address yet"
  - bind_failed: "Lodestar can't attach to {interface}. This usually needs Linux 5.7 or later"
  - unsupported: "this system can't limit crawling to one interface"

## zh
- Every new zh string is machine-drafted, as the glossary marks them (`vpn_down`, `crawl_interface`: TBD; machine-drafted).
