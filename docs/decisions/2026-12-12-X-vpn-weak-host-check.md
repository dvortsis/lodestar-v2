# X-vpn-weak-host-check decisions (PR pending)

On Windows, a crawl pinned to an interface now pauses as "VPN down" while weak-host send or forwarding is enabled. With either setting on, Windows can send a packet from a socket bound to the VPN adapter's address, and pinned with `IP_UNICAST_IF` / `IPV6_UNICAST_IF`, by the default route instead (measured on CI's Windows runner by X-vpn-bind-win-proof, #1409).

**The owner's decision (Ben, 2026-12-12T07:33Z),** answering "How should Lodestar close the Windows VPN pinning gap?" (add the check / measure more first / docs only): "Build the check", then "Add the check". This is his yes to new Windows API code, an `unsafe` FFI call through `windows-sys`, for this check only.

**Supersedes** `2026-11-29-X-vpn-bind-win.md`'s claim, repeated in `iface.rs`'s module comment, that `IP_UNICAST_IF` closes the weak-host send path. It doesn't. The option stays, and this check is what closes that path now.

## Step 0
1. **Which interfaces count: every connected interface of each family the crawl uses.** #1409 turned the settings on for both of its adapters at once, so it doesn't settle whether the pinned interface's setting, the default route's or some other one's matters. This uses the safe, broader rule the brief names:
   - weak-host send or forwarding enabled on **any** interface of the family counts, loopback included;
   - an interface Windows reports as not connected doesn't count, because it carries no packets;
   - the families are those the crawl interface has a usable address of (`Link::addrs`). A socket of another family is already refused by the pin (`NoFamily`).
   - **The cost:** a machine where any connected adapter forwards, such as one sharing its connection, pauses the crawl until forwarding is off there too. Narrowing the rule needs a per-interface measurement first.
2. **The API: one `GetIpInterfaceTable(AF_UNSPEC)` per check**, both families in one call, reading `WeakHostSend`, `ForwardingEnabled` and `Connected` from each `MIB_IPINTERFACE_ROW`. `GetIpInterfaceEntry` would need one call per interface and family.
   - **Features:** `windows-sys` stays at `=0.61.2`. It gains `Win32_NetworkManagement_IpHelper` (the call), `Win32_NetworkManagement_Ndis` (the row's `NET_LUID_LH`) and `Win32_Foundation` (the call's `WIN32_ERROR`). Features aren't locked, so `Cargo.lock` doesn't change.
   - **One `unsafe` block** (`crates/network-policy/src/host_model.rs`, `read`), with `#[allow(unsafe_code)]` on that statement and a `// SAFETY:` comment, as owner §2.90's block in `iface.rs`. The call, the row reads and `FreeMibTable` sit in the same block. Nothing between the call and the free returns or panics, so the table is freed on every path without a second block for a drop guard. The pointer starts null and is freed whenever Windows set it.
   - Fields are read through raw pointers, never a reference. Each `BOOLEAN` is read as its byte, so a value other than 0 or 1 can't make an invalid `bool`.
3. **Behaviour: exactly the interface being down.**
   - Windows' `check` reads the table after the adapter's own checks (`host_model::checked`). The guard runs it on its existing poll (`CHECK_EVERY`, 2 s), so the crawl pauses through the existing down state and resumes, under a new generation, at the first poll after the setting is off, without a restart. While down, the pool, claims and DHT pause, and pins are refused (`is_while_down`).
   - A failure to read the table is down too. So is a table with no row of a family the crawl uses, because the loopback interface always has one.
   - The free `pin`, which looks the interface up itself, now goes through the same check on Windows.
   - Linux and other platforms are unchanged.
   - **Stopped here: the distinct reason.** The fixed codes are defined (`HostModel::code`): `weak_host_send`, `forwarding` and `host_model_unreadable`. Making them `Down` reasons needs files outside this slice's owns, because `crates/lodestar/src/services.rs` matches every `Down` variant exhaustively so that each one reaches the status pill as itself. The files:
     - `crates/lodestar/src/services.rs` (the test `every_vpn_reason_reaches_the_stream_as_itself`);
     - `crates/api/src/dto/events.rs` (`VpnDown`, `from_code`, its test), with `web/src/lib/api/openapi.json` and `web/src/lib/api/schema.d.ts` regenerated;
     - for the wording: `web/src/lib/features/insights/overview/vpn.ts`, its test, and the en and zh `insights_overview_vpn_reason_*` strings;
     - the reason lists in `docs/metrics.md` (`crawler.interface`), `crates/api/src/dto/ops.rs` and `crates/pipeline/src/log_events.rs` (doc comments only).

     The proposed shape is one variant, `Down::HostModel(HostModel)`, whose code is the `HostModel` code. Until the runner grants those files, each reason maps to `down` (`HostModel::down`). The crawl pauses all the same; only the logged reason and the status sentence are the general ones.
4. **The unsafe-code guard needs** `"crates/network-policy/src/host_model.rs": 1` in `REVIEWED` (`.github/scripts/unsafe_policy.py`), which this PR doesn't edit. The runner lands it separately. Until then the `lint` job's unsafe-code check fails on this file, before fmt and clippy run.
5. **No new log event.** `pipeline.vpn_down` already logs the `Down` code as its `reason`.

## Tests
- **Every platform, with a fake table** (`host_model::tests`):
  - all settings off: up;
  - weak-host send on any connected interface: down;
  - forwarding on any connected interface: down;
  - both on: weak-host send is named;
  - a read error: down;
  - a table without a family the crawl uses: down;
  - another family's settings don't count, a disconnected interface's don't either;
  - through a `Guard`: weak-host send on pauses, off resumes; forwarding on pauses, off resumes; a read error pauses, readable resumes.
- **Windows CI:** the real table reads and has an IPv4 row (`windows_reads_the_ip_interface_table`).
- **Not added:** a Windows test that turns a setting on. It's optional in the brief, and #1409 already measures the path.
