# X-vpn-weak-host-check decisions (#1425)

On Windows, a crawl pinned to an interface now pauses as "VPN down" while weak-host send or forwarding is enabled. With either setting on, Windows can send a packet from a socket bound to the VPN adapter's address, and pinned with `IP_UNICAST_IF` / `IPV6_UNICAST_IF`, by the default route instead (measured on CI's Windows runner by X-vpn-bind-win-proof, #1409).

**The owner's decision (2026-12-12T07:33Z),** answering "How should Lodestar close the Windows VPN pinning gap?" (add the check / measure more first / docs only): "Build the check", then "Add the check". This is his yes to new Windows API code, an `unsafe` FFI call through `windows-sys`, for this check only.

**The runner's grants (2026-12-12T08:55Z):**
1. The owns widen for the distinct reason, as proposed at step 0: one `Down::HostModel(HostModel)` variant through `crates/lodestar/src/services.rs` (the exhaustive test), `crates/api/src/dto/events.rs` (`VpnDown`, `from_code`, its test) with `openapi.json` and `schema.d.ts` regenerated, `vpn.ts`, its test and the en and zh reason strings, and the reason lists in `docs/metrics.md`, `crates/api/src/dto/ops.rs` and `crates/pipeline/src/log_events.rs`, with the web size measure kept within its limits.
2. The unsafe-code guard's `REVIEWED` entry for `host_model.rs` lands in this PR, since it can't land before the file. The owner merges this PR himself because it changes a guard file.
3. **Size (runner §2.26, 2026-12-12T10:05Z):** the status sentence for the three new codes ships in this PR, and the Insights overview's size limit rises to fit it: 49.68 KB → 49,920 B, measured 49,858 B (+181 B), rounded up to 64 B (`web/.size-limit.mjs`).

**Supersedes** `2026-11-29-X-vpn-bind-win.md`'s claim, repeated in `iface.rs`'s module comment, that `IP_UNICAST_IF` closes the weak-host send path. It doesn't. The option stays, and this check is what closes that path now.

## Step 0
1. **Which interfaces count: every connected interface of each family the crawl uses.** #1409 turned the settings on for both of its adapters at once, so it doesn't settle whether the pinned interface's setting, the default route's or some other one's matters. This uses the safe, broader rule the brief names:
   - weak-host send or forwarding enabled on **any** interface of the family counts, loopback included;
   - an interface Windows reports as not connected doesn't count, because it carries no packets;
   - the families are those the crawl interface has a usable address of (`Link::addrs`). A socket of another family is already refused by the pin (`NoFamily`).
   - **The cost:** a machine where any connected adapter forwards pauses the crawl until forwarding is off there too. That includes an adapter sharing its connection, and may include virtual switches (Hyper-V, WSL) that enable forwarding. Narrowing the rule needs a per-interface measurement first.
2. **The API: one `GetIpInterfaceTable(AF_UNSPEC)` per check**, both families in one call, reading `WeakHostSend`, `ForwardingEnabled` and `Connected` from each `MIB_IPINTERFACE_ROW`. `GetIpInterfaceEntry` would need one call per interface and family.
   - **Features:** `windows-sys` stays at `=0.61.2`. It gains `Win32_NetworkManagement_IpHelper` (the call), `Win32_NetworkManagement_Ndis` (the row's `NET_LUID_LH`) and `Win32_Foundation` (the call's `WIN32_ERROR`). Features aren't locked, so `Cargo.lock` doesn't change.
   - **One `unsafe` block** (`crates/network-policy/src/host_model.rs`, `read`), with `#[allow(unsafe_code)]` on that statement and a `// SAFETY:` comment, as owner §2.90's block in `iface.rs`. The call, the row reads and `FreeMibTable` sit in the same block. Nothing between the call and the free returns or panics, so the table is freed on every path without a second block for a drop guard. The pointer starts null and is freed whenever Windows set it.
   - Fields are read through raw pointers, never a reference. Each `BOOLEAN` is read as its byte, so a value other than 0 or 1 can't make an invalid `bool`.
3. **Behaviour: exactly the interface being down.**
   - Windows' `check` reads the table after the adapter's own checks (`host_model::checked`). The guard runs it on its existing poll (`CHECK_EVERY`, 2 s), so the crawl pauses through the existing down state and resumes, under a new generation, at the first poll after the setting is off, without a restart. While down, the pool, claims and DHT pause, and pins are refused (`is_while_down`).
   - A failure to read the table is down too. So is a table with no row of a family the crawl uses, because the loopback interface always has one.
   - The free `pin`, which looks the interface up itself, now goes through the same check on Windows.
   - **The window:** a setting turned on mid-crawl is seen at the guard's next poll, up to `CHECK_EVERY` later, as with an adapter whose link drops without a socket error. Until then, sockets already pinned keep sending. Hearing the change at once (`NotifyIpInterfaceChange`) would be a second FFI call, outside the owner's yes for this check.
   - Linux and other platforms are unchanged.
   - **The distinct reason: one `Down` variant, `Down::HostModel(HostModel)`.** Its code is the `HostModel` code: `weak_host_send`, `forwarding` or `host_model_unreadable`. `pipeline.vpn_down` logs it as its `reason`, `GET /crawler` gives it as `interface.reason`, and the `/events` crawler frame carries it as `vpn_down` (`VpnDown::WeakHostSend`, `Forwarding`, `HostModelUnreadable`). `services.rs`'s exhaustive test maps each one, and the reason lists in `docs/metrics.md`, `ops.rs` and `log_events.rs` name them.
   - **The status sentence:** `vpn.ts` words them in the existing "VPN down: {reason}. Crawling stopped to keep your traffic on the VPN, and resumes on its own." `weak_host_send` and `forwarding` share one reason, "a Windows network setting (weak-host send or forwarding) could let crawl traffic leave outside the VPN", and `host_model_unreadable` reads "Lodestar couldn't read Windows' network settings" (en and zh). It says "VPN down", not "paused", as `docs/ui-glossary.md`'s `vpn_down` asks. The size limit rose for it (grant 3).
4. **The unsafe-code guard:** `"crates/network-policy/src/host_model.rs": 1` in `REVIEWED` (`.github/scripts/unsafe_policy.py`). The count must match exactly and a listed file must exist, so the entry can't land on `main` before this file does; it lands in this PR. Because the PR changes a guard file, the owner merges it himself. `unsafe-policy-guard` runs `main`'s copy of the script, so it fails on this PR until both are on `main`. `.github/scripts/test_unsafe_policy.py` pins `REVIEWED` exactly (`test_reviewed_sites_and_exceptions_are_exactly_these`), so it gets the same entry in this PR.
5. **No new log event.** `pipeline.vpn_down` already logs the `Down` code as its `reason`.

## Tests
- **Every platform, with a fake table** (`host_model::tests`):
  - all settings off: up;
  - weak-host send on any connected interface: down;
  - forwarding on any connected interface: down;
  - both on, in one family or two: weak-host send is named;
  - a read error: down;
  - a table without a family the crawl uses: down;
  - another family's settings don't count, a disconnected interface's don't either;
  - through a `Guard`: weak-host send on pauses, off resumes; forwarding on pauses, off resumes; a read error pauses, readable resumes; each pause gives its own reason (`Down::HostModel`).
- **The status sentence:** `vpn.test.ts` checks that `weak_host_send` and `forwarding` name the setting and `host_model_unreadable` names the unreadable settings, never the unknown-reason sentence.
- **The reason codes:** `iface`'s `down_codes_are_stable` lists the three new codes, `services.rs`'s exhaustive test maps each to the stream's `vpn_down` as itself, and `events.rs`'s test round-trips them.
- **Windows CI:**
  - the real table reads and has an IPv4 row (`windows_reads_the_ip_interface_table`);
  - the interface check and a pin that looks the interface up both read the host model: with a test's table on that thread, an adapter the check finds usable goes down while weak-host send or forwarding is on, a pin to it is refused, and it's usable again once both are off (`windows_check_and_pin_read_the_host_model`). It fails if Windows' check stops calling the host-model check.
- **Not added:** a Windows test that turns a setting on. It's optional in the brief, and #1409 already measures the path.
