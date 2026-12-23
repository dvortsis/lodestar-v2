# X-filter19-fix-b decisions (PR pending)

FILTER-19 follow-up (child-safety core; detail held, `docs/security/v1/README.md` §5). The runner made the calls by message (2026-12-23Z).

- **A torrent read in two ways (§20.4) reads again only the texts that differ:** the name and the paths that hold a character the matching once read as a word break. What the first reading found in the others stands for both. Every hit is the same as with two full reads, which a property test compares.
- **Reading is cheaper in three places,** with the same tokens: characters between words, plain letters in long words, and the copies a word's other readings are made in. Nothing is charged more, so no torrent is held as too large sooner.
- **The worst-case gate calibrates around every shape** instead of once at the start, and times again any shape over 10 ms. The limit stays 15 ms.
- **No verdict changes,** so `CORE_VERSION` stays.
- **The budget gate's processor entries stay as they are.** The runner asked for the Xeon 8573C's to be renewed, because its last job had little room. Over the 177 `filter budget` jobs of 2026-12-18 to 12-23 whose logs give the ratio (`docs/decisions/2026-10-30-X-filter-budget-8573C.md`'s method, each job against the EPYC 7763's median at the same engine code; then × 10.59 ÷ 11.06, as in `2026-12-22-X-filter-budget-cpus.md`):

  | Processor | Jobs | In the table | Now | Readings would be |
  |---|---|---|---|---|
  | Xeon 8573C | 29 | 1.097 | 1.084 (1.133 before the factor; 1.10–1.20 over its jobs) | 1.2% higher |
  | EPYC 9V45 | 27 | 0.944 | 0.849 | 11% higher |
  | EPYC 9V74 | 38 | 0.922 | 0.876 | 5.2% higher |
  | Xeon 8370C | 6 | 1.038 | 1.009 | 2.9% higher |
  | Xeon 6973P-C | 7 | 1.044 | 1.040 | 0.4% higher |
  | Xeon 6975P-C | 26 | 1.030 | 1.024 | 0.6% higher |

  The 8573C's is within 5%, so it isn't worth a change by itself. The two EPYCs' are past it, and `X-filter-budget-rederive` renews every entry at once, after `X-filter-perf-1223` has given the engine more room.
