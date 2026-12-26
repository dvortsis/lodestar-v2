# X-cr-qual-watch-start decisions

- **What happened:** G-cr-qual-1 stopped about 10 s after its watch began, with `lodestar_restarted` and no verdict. Lodestar hadn't restarted. It had started at 16:46:04.372Z, and the watch began at 16:46:04.825Z.
- **Why:** the watch asked Docker for events since a whole second, so its second check was given the container's own start. Docker no longer held the events of that minute, so this was read from the code and the times. A test replays those times: the old code stops at its second check with `lodestar_restarted`, and the new code runs on. Any run whose watch begins in the second in which a container started would stop this way.
- **An event counts from the moment the watch began, to the nanosecond.** The watch asks Docker for exact times. It also reads each event's own time and drops what's older, so whole seconds can't bring the fault back. The same goes for the VPN container.
- **Nothing falls between two checks.** Each check looks 2 s further back than the last one ended, and an event already judged isn't judged again.
- **A second gap, found on the way:** when a reading failed between fetching the events and judging Lodestar's, those events were lost. The next check now judges them.
- **An event line without a readable time is a failed reading,** never "no event".
- **What counts as a failure is the same as before,** and so is every pass mark. A restart, kill, stop or death right after the watch began still ends the run.
- **The dry run now runs the watch itself:** three full checks, begun straight after its container's start, and it fails if they stop. Until now it only tried each reader once, so it couldn't show this fault. It has one container, which stands in for both, and a made-up tunnel, as there's no VPN at that point.
- **A stop at a container says what it saw,** in one line of the log: the names of the fields that differed, and the events that counted, each with its milliseconds since the watch began. It holds fixed words only, no id, address or path, and the verdict doesn't read it.
- **Limit:** if the machine's clock is set back during a run, an event in the repeated time before the watch's start isn't counted. A restart still shows, because the container's start time and process are compared too.
