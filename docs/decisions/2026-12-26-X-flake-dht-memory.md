# X-flake-dht-memory decisions

- **The DHT memory test counts a high-water mark below its starting size as no growth.** The kernel keeps `VmHWM` from rougher counters than `VmRSS`, so in the short CI run, whose second node starts where the first one peaked, the mark can read a little below the size just taken, and the subtraction overflowed.
- **Tests only.** The weekly measurements run each node in a process of its own and are unchanged, and so is their bound.
