PASS, p95 line not exercised

Next: CR-COMB makes the Balanced preset with these switches the default.

Notes:
- torrents were stored before the first reading; the folder was checked empty before the start

| Line | Value | Limit | Result |
|---|---|---|---|
| 24 h mean, new searchable torrents a minute | 126.52 | at least 100 | met |
| lowest hour, new searchable torrents a minute | 114.45 | at least 70 | met |
| p50 discovery to searchable, in a backlog | 30 s, 182446 samples | at most 120 s | met |
| p95 discovery to searchable, without a backlog | —, 0 samples | at most 600 s | not exercised |
| memory slope over hours 12 to 36, upper bound, MiB an hour | 0.94 | at most 2 | met |

The slope behind the memory line, hours 12 to 36: 0.76 MiB an hour, 95 % interval 0.59 to 0.93.

Memory, reported and not judged:
- Over hours 12 to 24 alone: 1.44 MiB an hour, 95 % interval 0.95 to 1.93.
- Stored in hours 24 to 36: 110.27 a minute, 105.06 in the slowest hour.
- For each 1,000 torrents stored in hours 12 to 36: 0.11 MiB, 95 % interval 0.09 to 0.14, at 6880.36 stored an hour.
- With time alone, what's stored set aside: -6.01 MiB an hour.
