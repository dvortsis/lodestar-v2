# X-pack-switch-scan decisions

Part one of X-pack-switch-scan: the pack prefilter a library scan reads when a pack is switched on or an override makes a pack hold more (§20.6, §20.7). The scan itself, its wiring and its tests are X-pack-switch-scan-b. Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns: `crates/filter/src/packs/prefilter.rs` and its tests (`crates/filter/src/packs/prefilter/tests.rs`), the module's line in `crates/filter/src/packs/mod.rs`, and this file.

## The prefilter
- **`Prefilter::new(name, files, other_readings)` reads a stored torrent's name, file paths and sizes once, with no classification and no release parse. `Prefilter::may_match(rule)` is `false` only where no version of the rule matches the torrent.** A scan runs the rule itself (`Ctx::matches`) only where it's `true`.
  - "No version" covers every version the manifest keeps code for (`Manifest::builtin`), so MW-2@1 and FK-2@1 are covered as well as the versions this build ships.
  - It also covers every reading of the torrent's text, the Adult reading, and any Neutralize entries.
- **Each rule's test is a condition every match needs, read from the code the rule and the classifier run.** `gate_kind` names the kind of test for each rule:

  | Kind | Rules | What it reads |
  |---|---|---|
  | `Kept` | MW-1, MW-2, MW-6, UC-2, LU-1, LU-3, FK-2, FK-4, FK-5 | The classifier's reasons and structure, from the kept name and every file, as the classifier reads them |
  | `OneReading` | MW-3, MW-4, MW-5, LU-2, LU-4, SP-1, SP-2, SC-1, SC-2, UC-1 | Words or extensions from the name or a file, tested where the torrent has one reading; otherwise that part is met. Their classifier parts are tested as `Kept` |
  | `Weak` | FK-1 | The classifier's `name-mismatch` conditions on the files; most torrents pass |
  | `Full` | UC-3 | No test: the rule reads the release parser's source and group |
  | `AtCommit` | SP-3, SP-4 | Never in a scan: they match only from what the writer counts at commit (the flooding level, the clone's original), which a scan has none of (`Ctx::new`) |

- **Why the parts hold in every reading:**
  - Every reading is judged with the kept classification (`readings::Other`), so the classifier's parts read the kept text.
  - "One reading" is the engine's own plan (`readings::Other::is_some`, which the caller passes): a torrent whose name and paths are ASCII, in an ASCII-compatible or no legacy encoding, or one recorded as UTF-8.
- **Words are read by the function the rules read them with** (`lodestar_classify::crack::words`), so case folding is the rules' own.
  - No word is blanked (§20.5.5). The words a rule counts once Neutralize entries are blanked are a subset of the raw words; MW-6 and UC-2 also need the classifier's `cracked` reason, which reads the raw text.
  - The guards that keep a rule from matching (SC-1's and SC-2's `trainer`/`mod`/`offline`, FK-2's `trailer`/`sample`, MW-2@2's production pack, FK-2@2's episode pack) are left out.
  - Every file is read, not only the first `MATCH_FILES`.
- **A crack word (MW-6, UC-2) is looked for in the name and in every path segment:** the classifier reads crack words from the name, or from the file or folder an uninformative name was resolved from (`Effective::resolved_from`).
- **The prefilter reads the classifier's public API only** (`ext`, `crack`, `lure_hits`, `Composition`, `Structure::scan`). No visibility in `lodestar-classify` changes.
  - The packs' word lists, `site_advert` and `stuffed` are read from `packs`' own child module, with no visibility change either.
  - The `tiny-video` size (40 MiB) is repeated in the prefilter. The classifier's constant is private, and the property test holds the two together at the boundary sizes.

## Tests
- **`the_gate_never_refuses_a_match` is a property test over generated torrents.** Names and paths are built from every keyword the rules and the classifier read, separators, letters that lowercase to ASCII (U+212A), text in other scripts, and U+FFFD. Files use the extensions and size boundaries the rules read (0, 64 KiB, 40 MiB), padding, and the disc and sample folders.
  - Each torrent is tried with no legacy encoding, Shift_JIS, GBK and UTF-8, and with Neutralize entries.
  - Some cases add the files the rarer rules need (a lure note beside an archive, an installer beside a film), or put every file in one folder so the name is read from it.
  - For each one, every version of every rule is run on every reading, as detection classified it and as an Adult reading, with and without the Neutralize entries.
  - Wherever one matches, the gate must say `true`.
- **CI runs 1,500 cases, under a second.** `PREFILTER_CASES` sets more: 300,000 cases pass locally in 29 s.
- **`the_generator_reaches_every_rule` checks that the generator reaches every rule.** It runs the same cases from a fixed seed. Every rule a scan can match must match at least 5 times in torrents with one reading, where every part of its test is tried (UC-3, the rarest, matches 8 times in 1,500), and SP-3 and SP-4 never match. The property can't hold by never reaching a rule.
- **`ordinary_torrents_pass_few_rules` holds the gate's selectivity:** a film, a TV episode, an album, an ebook and a disc image pass only FK-1 and UC-3, or UC-3 alone.
- **`every_rule_has_a_gate_decision` lists all 23 rules with their kind.**
  - `gate_kind` is an exhaustive match, so a rule added to `PackRule` doesn't build until it has a kind.
  - It fails until the rule is listed in the test, so no rule is left out of a scan unnoticed.
