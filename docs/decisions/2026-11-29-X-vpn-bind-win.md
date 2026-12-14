# X-vpn-bind-win decisions (PR pending)

Follow-up to X-vpn-bind (`2026-11-28-X-vpn-bind.md`, #1167) and X-vpn-bind-ui (`2026-11-28-X-vpn-bind-ui.md`, #1191). The owner allowed one Windows-only `unsafe` `setsockopt` in `crates/network-policy` (`docs/owner-decisions.md` §2.90, 2026-11-28T17:30Z). This slice adds it and lifts the Windows refusal. It supersedes slice A's "Windows: refused until X-vpn-bind-win" and slice B's Windows refusal at save.

*Corrected by `2026-12-12-X-vpn-weak-host-check.md` (#1425): a socket pinned with `IP_UNICAST_IF` can leave by the default route while Windows' weak-host send or forwarding is on, so that check pauses the crawl in that case (runner records r53).*

## The `unsafe` block (owner §2.90)
- **The only `unsafe` in the crate**, in `crates/network-policy/src/iface.rs`, compiled on Windows only:

```rust
#[cfg(windows)]
fn set_unicast_if(socket: &Socket, v6: bool, index: u32) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{SOCKET, SOCKET_ERROR, setsockopt};
    let (level, name, value) = unicast_if(v6, index);
    // SAFETY: `socket` is borrowed for the whole call, so its handle is an
    // open socket. `optval` points at `value`, a `u32` on this stack frame
    // that outlives the call, and `optlen` is exactly its size (4): both
    // options take a DWORD. setsockopt only reads `optlen` bytes from
    // `optval` and keeps no pointer to it.
    #[allow(unsafe_code)]
    let rc = unsafe {
        setsockopt(
            socket.as_raw_socket() as SOCKET,
            level,
            name,
            (&raw const value).cast(),
            size_of::<u32>() as i32,
        )
    };
    if rc == SOCKET_ERROR {
        return Err(unicast_if_failed(io::Error::last_os_error()));
    }
    Ok(())
}
```

- **Built like §2.35's store exception.** The crate's `Cargo.toml` sets `unsafe_code = "deny"` instead of the workspace's `forbid`. Its other lints are copied from the root `[workspace.lints]` and kept in step, as `crates/store/Cargo.toml` does. The `allow` covers that one statement and nothing else.
- **The dependency:** `windows-sys =0.61.2` (Windows only, feature `Win32_Networking_WinSock`). It was already in `Cargo.lock` through `socket2` 0.6.5, with that feature, so the tree gains no crate, and its licence text already ships in `web/licenses/rust.json` (runner, step 0).
- **The value is portable and tested everywhere** (`unicast_if`):
  - `IP_UNICAST_IF` (level `IPPROTO_IP`) takes the interface index in network byte order;
  - `IPV6_UNICAST_IF` (level `IPPROTO_IPV6`) takes it in host order.
  - The numbers (0, 41, 31, 31) are written locally, so the byte-order test runs on Linux. A Windows test checks them against `windows-sys`.

## Where it's set
- **In the Windows `pin_os`, which every crawl socket's pin already goes through** (`Guard::pin`, and the free `pin`). The call sites don't change:

| Socket | Call site |
|---|---|
| DHT UDP, each `[dht].bind` address | `dht/src/node/mod.rs` `bind` |
| Peer-wire TCP dials | `peer-wire/src/fetch.rs` `pinned_dial` |
| UDP tracker scrapes | `tracker-scrape/src/udp.rs` |

- **The order inside the pin:**
  1. The guard's last check: down is refused (`is_while_down`), as before.
  2. The interface's address of the socket's family (`NoFamily` if there is none), as before.
  3. A specific bind address that isn't the interface's is refused, as before.
  4. Last, the socket's own family's option, set to the index from the guard's last check. The index is never looked up again per socket.
- **The option's family is the address's** (runner, review of #1199). Every caller makes its socket with `Domain::for_address(addr)` from the same address it pins, so the two can't disagree. Reading the family from the socket was tried and dropped: socket2 has no safe domain accessor, and Winsock answers `IPV6_V6ONLY` on an IPv4 socket too, so that read refused every IPv4 pin (Windows CI at 31fc9d59). A caller that mixed them still gets no usable socket: the wrong option is refused (a refused pin), or the bind of the returned address fails before any packet (`windows_a_socket_of_the_other_family_gets_no_usable_pin`).
  - **Set aside (runner, review of #1199):** reading the family with `getsockopt(SO_PROTOCOL_INFOW)` would be a second `unsafe` call, which needs the owner (§2.90). Passing the socket's `Domain` into `Guard::pin` would change three callers outside this crate and only copy a value the address already carries.
- **An IPv4-mapped address (`::ffff:a.b.c.d`) is a refused pin** (runner, review of #1199): a dual-stack socket would send it as IPv4, which `IPV6_UNICAST_IF` may not cover. The pin refuses it, as the address asked for or the address it would bind, before any option is set (`no_mapped`, `a_mapped_address_is_a_refused_pin`). The interface's own addresses come from the adapter list and are never mapped, and the DHT's IPv6 sockets are v6-only, so this guards future callers.
- uTP and BEP 33 ride the DHT's sockets, so they're covered by the DHT pin, as on Linux.

## Fail closed (owner §2.90)
- **A failed set is a refused pin**, with its own marker (`UnicastIf`, `is_unicast_if`) inside the pin's failure. `is_refused` is true for it, so the DHT, dials and scrapes treat it as any refused pin today: the DHT plugin logs `pipeline.vpn_pin_failed` and holds the guard at `bind_failed`, and a dial or UDP scrape fails before sending anything. The socket is never bound or used.
- **It never trips the guard on its own.** The only exception is an error that's already a trip on Windows (`WSAEADDRNOTAVAIL`, `is_gone`, unchanged).
- **No index, or index 0, is refused before the call.** Windows reads 0 as "unset", which would leave the socket on any route.
- **One index per adapter.** Windows gives an adapter's IPv4 entries its `IfIndex` and its IPv6 entries its `Ipv6IfIndex`. They have been the same number since Vista. The check keeps the index the kept addresses' entries share (`windows_index`). If they ever differ, or one is missing, the link has no index, so every pin is refused rather than pinned to the wrong interface.

## HTTP trackers stay off on Windows (runner, review G; unchanged)
- reqwest gives no per-socket hook, so its sockets can't get `IP_UNICAST_IF`. With an interface set on Windows, the HTTP client still isn't built and HTTP trackers aren't scheduled. They're counted with the host-named ones in `pipeline.vpn_trackers_skipped`, as slice A decided. Nothing changes there.

## The refusal lifts
- **Start (`config.toml`):** `InterfaceRefusal::Windows`, `windows_refused()` and the `windows` parameter of `crawl_interface_name` are gone (runner, step 0 Q1). Windows now applies only its own friendly-name rule (`check_windows_name`), as every platform applies its own.
- **Save and import:** `WINDOWS_INTERFACE` is gone. A name Windows' rule refuses gets a Windows message ("up to 256 characters, with no control characters and no space at the start or end"), because the old message stated Linux's rule. An import carrying an interface is refused only for the reasons a save is, such as a specific `dht.bind`.
- **The fail-closed poison** for a saved value of the wrong type changes from `/` to ` /` (self-found). `/` is a valid friendly name on Windows, so it would no longer fail the start there. ` /` breaks both rules: Linux's (space, `/`) and Windows' (a leading space). The poison only replaces a bad value in memory at load and is never written back, so no saved `/` exists to carry over (runner, review of #1199).
- **Help text:** "Not available on Windows yet." and "暂不支持 Windows。" are dropped from `settings_crawler_interface_help`. The e2e test's mocked server refusal becomes the invalid-name message, so the "server refusing a value" part still tests a real message (runner, step 0 Q2).
- **Size:** `npm run size:ci` passes with every limit unchanged. The strings only got shorter.
- **User docs:** `docs/user/` was searched for "Windows" near "VPN" and "interface". No page says Windows lacks the VPN interface, so no page changes. D-vpn-guide writes the how-to.

## Tests
- **Every platform:**
  - the byte order (`unicast_if_byte_order`);
  - no index or index 0 is a refused pin that doesn't trip the guard, and a `WSAEADDRNOTAVAIL` from the set does trip it, on Windows only (`a_missing_index_is_a_refused_pin`);
  - the shared-index rule (`the_windows_index_is_the_one_both_families_share`);
  - the settings and start tests: a valid name is accepted, Windows included. On Linux, the tests that were gated off Windows now run unchanged.
- **Windows CI:**
  - the constants against `windows-sys`;
  - each family pinned to loopback's index: the set succeeds, the socket binds loopback's own address and reaches a loopback server (`windows_pins_each_family_to_the_interface_index`);
  - the same for a TCP dial, as peer-wire makes: the option is set on a stream socket and the pinned socket connects to loopback within 10 s (`windows_pins_a_tcp_dial_to_the_interface_index`; self-review);
  - an index no interface has (`0x00FF_FFFF`): the stack itself refuses the set, the pin fails closed, and the socket is left unbound (`windows_refuses_a_pin_to_an_index_no_interface_has`);
  - a link without an index is refused through the guard;
  - save, import and start accept a set interface (`windows_accepts_a_saved_interface`, `this_windows_build_accepts_a_crawl_interface`).
- **Not yet: the `getsockopt` read-back.** It needs a second, test-only `unsafe` block. §2.90 covers one `setsockopt`, so the runner has put it to the owner, recommending a block under `#[cfg(all(windows, test))]`, never in a shipped binary (runner, step 0 Q3). If the owner agrees, it lands as its own follow-up. Until then, the nonexistent-index refusal shows that the call reaches the stack. That rests on Windows checking the index when the option is set, which Microsoft doesn't document (self-review). If the Windows run shows it doesn't check, the runner decides what replaces it; it is never weakened.
- **A behavioural test is a follow-up in every case** (runner, review of #1199; queued as X-vpn-bind-win-proof): a socket given a real adapter's index with loopback's address can't reach loopback. It shows that the option takes effect, not only that it's accepted.
- **Errors:** a failed set reads `io::Error::last_os_error()` (GetLastError). Winsock's own `WSAGetLastError` returns the same value, but calling it would be a second `unsafe` call, so it isn't used.
- **Still not proven in CI:** Windows against a real VPN adapter with forwarding or Internet Connection Sharing on. CI has neither.
