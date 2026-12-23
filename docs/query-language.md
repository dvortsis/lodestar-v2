# Searching in Lodestar

Lodestar keeps an **index** (a searchable list) of the **torrents** it has found. A torrent is a description of a set of files that people share over BitTorrent; Lodestar stores that description, not the files themselves. This page shows how to search that list.

You can ignore everything after "Start here" until you need it. Most searches are plain words.

## Start here

Type words in the search box. A torrent must contain **all** of them to match.

| Goal | Type | Why |
|---|---|---|
| Find a title | `big buck bunny` | All three words must appear in the name or in a file name. |
| Find an exact phrase | `"big buck bunny"` | Quotes keep the words together, in order. |
| Leave something out | `big buck bunny -cam` | A minus sign removes matches that contain `cam`. |
| Either word | `bunny \| squirrel` | The `\|` means "or". |
| Only big files | `big buck bunny size:>4GB` | `size:` filters by the torrent's total size. |
| Only a video format | `big buck bunny res:1080p` | `res:` is the picture size. `4k` also works. |
| Only recent finds | `big buck bunny discovered:<7d` | `d` is days: found in the last 7 days. |
| Look up one torrent | Paste its **info hash** or a **magnet link** | The info hash is the 40-character code that identifies a torrent. A magnet link is a link that contains it. |

Things to know:

- Capitals, accents and punctuation don't matter. `Big.Buck.Bunny` and `big buck bunny` match the same torrents.
- A filter is a word, a colon and a value, with no spaces: `size:>4GB`. These are called **fields**.
- Several values after one field mean "any of": `type:movie,tv`.
- If a search finds fewer than 10 results, Lodestar also tries singular and plural forms of your words. You don't need to do anything.
- If you mistype a field name that is three or more letters, one typo from a real field, Lodestar suggests the right one. Otherwise it searches your text as plain words, so `rs:1080p` finds nothing useful. Field names are lowercase: `Size:>4GB` is also read as plain words.
- A typo in a plain word finds fewer results. Put `~` in front (`~bnuny`) to also match close spellings.

Not everything in the original plan works yet. This page marks it clearly; see [Not available yet](#not-available-yet).

### What happens when you search

```mermaid
flowchart TD
    A[You type a search] --> B[Lodestar reads it]
    B -->|Can't read it| E[An error shows which part]
    B --> C[Find exact matches]
    C -->|10 or more| F[Show results, best first]
    C -->|Fewer than 10| D[Also match plural and singular forms]
    D --> F
```

In words: Lodestar reads your search first. If it can't, it shows an error that points at the problem. If it can, it finds the exact matches. With fewer than 10, it also tries singular and plural forms. Those matches usually rank below the exact ones.

### Recommended habits

- **Start with plain words (recommended).** Add one filter at a time and watch the result count change.
- **Use `size:` and `res:` before long lists of words.** They narrow results faster and don't depend on how a release was named.
- **Leave hidden results hidden (recommended).** Filter rules hide torrents on purpose. See [Hidden torrents and Adult](#hidden-torrents-and-adult).

## Full reference

The rest of this page is the precise reference: every field, operator and error. It describes what Lodestar does today, and it marks plans that aren't built yet. Every example in a code block on this page is checked by a test (`crates/search/tests/doc_examples.rs`) that runs it through the real parser. Blocks tagged `query` must parse. Blocks tagged `query-fail` must fail with the message shown after `=>`.

**Version 1.0 (2026-12-11).** This reference matches the code on `main` at that date. Each section ends with a **Source** line naming the code that implements it and the tests that hold it. Where this page and the code disagree, the code is right and this page is the bug. The plan it implements is `docs/architecture.md` §8. How relevance ranking scores and orders results is in [`relevance.md`](relevance.md).

- [The basics](#the-basics)
- [Operators](#operators)
- [Fields](#fields)
- [Sizes, counts and shares](#sizes-counts-and-shares)
- [Dates](#dates)
- [Swarm health](#swarm-health)
- [Files inside torrents](#files-inside-torrents)
- [Pasting a hash or magnet link](#pasting-a-hash-or-magnet-link)
- [Same payload under another name](#same-payload-under-another-name)
- [Finding a release by its catalogue ID](#finding-a-release-by-its-catalogue-id)
- [Regular expressions](#regular-expressions)
- [How results are ranked](#how-results-are-ranked)
- [Plurals fallback](#plurals-fallback)
- [Counts, pages and "reload"](#counts-pages-and-reload)
- [Errors](#errors)
- [Where results come from](#where-results-come-from)
- [Hidden torrents and Adult](#hidden-torrents-and-adult)
- [Not available yet](#not-available-yet)
- [Limits](#limits)

## The basics

- Words are joined with AND: `big buck bunny` needs both.
- Case, accents and punctuation don't matter. `Big.Buck.Bunny`, `big_buck_bunny` and `BIG BUCK BUNNY` all match the same torrents.
- A field narrows the search to one kind of fact: `res:2160p`, `size:>4GB`. A field name is lowercase and ends in `:`, with no space before the value.
- An empty search lists everything (browse), in the sort order you pick.

```query
big buck bunny res:2160p hdr:dv size:>20GB
"big buck bunny" -cam year:2008 type:movie
```

**Source:** the parser is `crates/search/src/query.rs` (`parse_with`, `lex`), and its AST compiles to index queries in `crates/search/src/compile.rs`. Case, accent and punctuation folding is the name tokenizer, `crates/search/src/tokenizer.rs` (unit tests `folding`, `release_names`, `camel_case_and_acronyms`, `cjk_bigrams`). An empty query parses to `Node::All` (`parse_with`).

## Operators

| You type | Means |
|---|---|
| `big buck bunny` | both words (AND is implied) |
| `big AND bunny` | the same, written out |
| `bunny \| squirrel`, `bunny OR squirrel` | either |
| `-cam`, `!cam` | leave out torrents that match `cam` |
| `(bunny \| squirrel) AND 2019` | grouping |
| `"big buck bunny"` | the exact phrase, words side by side |
| `big NEAR/5 bunny` | the words within 5 words of each other, in either order |
| `comput*` | any word starting with `comput` (at least 2 letters before the `*`) |
| `~bnuny` | a word close to this one: 1 typo for words under 6 letters, up to 2 from 6 on (at least 3 letters) |

Details that trip people up:

- **OR binds loosest.** `a b | c` means `(a b) | c`. Use brackets when in doubt: `a (b | c)`.
- **`-` and `!` negate only when a term follows.** `WEB-DL` is one word, and a `-` on its own or before `)` or `|` is a plain character.
- **There is no `NOT` keyword.** Only `-` and `!` negate; `big NOT cam` searches for the three words `big`, `NOT` and `cam`. (`AND`, `OR` and `NEAR` must be capitals to count as operators.)
- **NEAR** joins words and phrases, all in the same field, with one distance per chain: `a NEAR/3 b NEAR/3 c`. Bare `NEAR` means 5 (`a NEAR b` is `a NEAR/5 b`). The distance is 1–50, and a chain holds up to 16 words.
- **Phrases** are checked against the name. Names keep word positions; folder and file paths inside torrents don't, so `path:"a b"` means "both words in the path", not "side by side". To match a phrase inside a file name, use `file:"…"`.
- **Two negations cancel.** `--cam` is the same as `cam`.
- Negation is exact. `-cam` only removes torrents that really contain `cam`, even when the plurals fallback widened the rest of the search.

Examples that parse:

```query
big AND bunny
bunny | squirrel
bunny OR squirrel
(bunny | squirrel) AND 2019
a b | c
a (b | c)
bunny -cam
bunny !cam
big NOT cam
-(cam | ts)
WEB-DL
big NEAR/5 bunny
big NEAR buck NEAR bunny
a NEAR/3 b NEAR/3 c
comput*
~bnuny
--cam
```

**Source:** `crates/search/src/query.rs`: the lexer (`lex`: a `-` or `!` negates only before a term), the precedence (`Parser::or`, `and`, `near`, `unary`), NEAR's limits (`MAX_NEAR` 50, `MAX_NEAR_WORDS` 16) and `word` (prefix and fuzzy rules: fuzzy distance 1 under 6 letters, else 2). Unit test `words_phrases_and_operators`; behaviour in `crates/search/tests/query.rs` (`text_operators`). Phrases and NEAR run on the name (`phrase_field` in `crates/search/src/compile.rs`), and `file:"…"` on the file index (`crates/search/src/files.rs`). The negation rule is in `compile.rs` (`Node::Not` compiles with `f.exact()`, never the stem tier).

## Fields

Add a field name and a colon. Several values in one field, separated by commas, mean "any of": `type:movie,tv`.

### Words

| Field | Searches | Example |
|---|---|---|
| (none) | the name and the paths of the files inside | `big buck bunny` |
| `name:` | the torrent's name only | `name:"big buck bunny"` |
| `title:` | the resolved title, which is what Lodestar worked out the release is, including alternative titles | `title:squirrel` |
| `path:` | folder and file names inside the torrent | `path:extras` |

`name:`, `title:` and `path:` take a word, a `word*` prefix, a `~fuzzy` word, or a quoted phrase.

```query
name:"big buck bunny"
title:squirrel
title:"big buck bunny"
path:extras
path:"big buck"
path:subs*
```

**Source:** `FIELDS` in `crates/search/src/query.rs` lists every field name. `per_field` in `crates/search/src/compile.rs` maps the word fields to the index's `name`, `path` and `title` fields (`crates/search/src/schema.rs` describes each). `title:` covers the effective title and each alternative title, at most eight (`crates/search/tests/enrichment.rs`, `at_most_eight_titles_are_indexed_ranked`). A path keeps no word positions (`Fields::path`), which is why `path:"…"` means "both words".

### Facts about the release

These are read from the name and the files, then stored in a normal form. Aliases work: `codec:x265` finds the same as `codec:h265`, and `res:4k` is `res:2160p`.

| Field | Values | Examples |
|---|---|---|
| `type:` | `movie`, `tv`, `music`, `audiobook`, `ebook`, `comic`, `software`, `game`, `images`, `video`, `other`, `adult` | `type:movie,tv` |
| `res:` | a resolution: `2160p`, `1080p`, `4k`, or `1080` | `res:2160p` |
| `hdr:` | `dv`, `hdr10`, … as the release parser reads them | `hdr:dv` |
| `codec:` | video codec: `x265`, `h265`, `x264`, `av1`, … | `codec:x265` |
| `audio:` | audio codec: `atmos`, `flac`, `dts`, … | `audio:atmos` |
| `lang:` | a language, by name or two-letter code | `lang:fr` |
| `group:` | the release group, as written | `group:ntb` |
| `has:` | `bluray`, `dvd`, `cue`, `sfv`, `par2`, `multipart`, `steam`, `repack`, `sample`, `subs`, `proof`, `nfo`, `comics`, `photos` | `has:subs,cue` |
| `resolved:` | how the title was found: `files`, `folder`, `structure` | `resolved:files` |
| `adult:` | `scene`, `movie`, `photos`, `comics`, `game`, `vr`, `audio` | `adult:vr` (see [Adult](#hidden-torrents-and-adult)) |
| `year:` | a year or range; a pack that spans years matches any of them | `year:2019..2021` |
| `s:` | a season number; an `S01-S03` pack matches `s:2` | `s:2` |
| `e:` | an episode number, including ranges and absolute numbers | `e:5` |
| `junk:` | the junk score, 0–100: how likely the torrent is a lure (fake files, executables hidden in media, mismatched names) | `junk:<20` |
| `ext:` | file extensions inside the torrent, with or without the dot | `ext:mkv,mp4` |

A value Lodestar doesn't know for `type:`, `has:`, `resolved:` or `adult:` is an error that lists the valid ones. These errors check the lists in the table:

```query-fail
type:cartoon => type: expects one of movie, tv, music, audiobook, ebook, comic, software, game, images, video, other, adult
has:poster => has: expects one of bluray, dvd, cue, sfv, par2, multipart, steam, repack, sample, subs, proof, nfo, comics, photos
resolved:plugin => resolved: expects one of files, folder, structure
adult:cartoon => adult: expects one of scene, movie, photos, comics, game, vr, audio
```

For `res:`, `hdr:`, `codec:`, `audio:` and `lang:`, a value is read the way the release parser reads it in a name, so its aliases land on the stored form. A value the parser doesn't know is kept as written if it is plain letters, digits, `+`, `-` and `.`, and is an error otherwise. `group:` is kept as written, lowercased. A keyword value is at most 64 bytes.

```query
type:movie,tv
res:2160p
res:4k
res:1080
hdr:dv
codec:x265
codec:h265
audio:atmos
lang:fr
group:ntb
has:subs,cue
has:nfo
resolved:files
resolved:files,folder
year:2019..2021
s:2
e:5
s:1 e:2
junk:<20
ext:mkv,mp4
ext:.FLAC
adult:vr
```

```query-fail
codec:a$b => codec: can't read
ext:mk_v => ext: expects extensions like mkv,mp4
```

**Source:** `tag_value` and `tag_help` in `crates/search/src/query.rs` (the lists come from `lodestar_classify`'s `ContentType::ALL`, `Structure::NAMED`, `ResolvedVia::ALL` and `AdultKind::ALL`; `MAX_TAG_BYTES` 64); unit tests `fields_and_values`, `enrichment_fields`, `a_bare_resolution_reads_as_its_p_form` and `stored_values_normalise_to_themselves`. `ext:` values are 1–10 letters or digits after any leading dots (`field_value`, `FieldKind::Ext`). Years, seasons and episodes index every number of a span (`Fields::year`, `season`, `episode` in `crates/search/src/schema.rs`).

### Yes/no fields

Write `yes`, `no`, `true`, `false`, `1` or `0`.

```query
private:no
v2:yes
hybrid:true
imported:no
backfill:yes
partial:no
ambiguous:yes
flagged:yes
demoted:yes
```

```query-fail
private:maybe => private: expects yes or no
```

| Field | Meaning |
|---|---|
| `private:` | the torrent is private: it only works through its own tracker, not the **DHT** (the shared address book BitTorrent computers use to find each other) |
| `v2:` | BitTorrent v2 metadata |
| `hybrid:` | v1 and v2 together |
| `imported:` | came from an import, not from the DHT |
| `backfill:` | first seen during **backfill**, the crawler's first 30 days, when everything it meets is new to it. The discovered date is then only "when Lodestar first saw it" |
| `partial:` | only some of its files were indexed |
| `ambiguous:` | Lodestar couldn't tell which of several titles it is |
| `hidden:` | hidden by a filter rule (see [Hidden torrents](#hidden-torrents-and-adult)) |
| `demoted:` | pushed down by a filter rule |
| `flagged:` | flagged by a filter rule |

**Source:** `FieldKind::Flag` in `crates/search/src/query.rs` (`field_value` reads the six spellings; `partial:` is the index flag `files_partial`). The backfill window is 30 days (`crates/pipeline/src/lib.rs`, the `backfill` default).

### Excluding with `!` and `-`

`!ext:exe` and `-ext:exe` mean the same: leave out torrents with an `.exe` file. This works for any field.

```query
!ext:exe
-ext:exe
-type:adult
```

**Source:** the lexer reads `!` and `-` alike (`lex` in `crates/search/src/query.rs`).

### Aliases

`age:` is another name for `discovered:` (`age:<6h`).

```query
age:<6h
```

`s:` and `e:` are the season and episode fields. `magnet:` and `hash:` are covered [below](#pasting-a-hash-or-magnet-link).

**Source:** `FIELDS` in `crates/search/src/query.rs` maps `age` to the same field as `discovered`.

## Sizes, counts and shares

Ranges work the same way everywhere:

| You write | Means |
|---|---|
| `size:4GB` | exactly 4 GB |
| `size:>4GB`, `size:>=4GB` | more than / at least |
| `size:<700MB`, `size:<=700MB` | less than / at most |
| `size:700MB..1.5GB` | from – to, both ends included |
| `size:1GiB..<4GiB` | from 1 GiB up to, but not including, 4 GiB |
| `size:..2GiB`, `size:1GB..` | open-ended |

- **Units mean what you type.** `KB`, `MB`, `GB` and `TB` count in thousands: `size:>10GB` is more than 10,000,000,000 bytes. `KiB`, `MiB`, `GiB` and `TiB` count in 1,024s: `size:>10GiB` is more than 10,737,418,240 bytes, about 7% more. Letter case doesn't matter. No unit means bytes.
  - Single letters (`1.5G`, `700M`) count in 1,024s, like `GiB` and `MiB`.
  - `piece:` always counts in 1,024s, because piece lengths are powers of two: `piece:16MB` is 16 MiB.
  - Lodestar *shows* sizes in `KiB`, `MiB` and `GiB`. Your search keeps the unit you typed: for `size:>=10GB` the filter chip reads "Size: at least 10 GB", and the address bar keeps `size:>=10GB`.
- **Saved filter rules keep their meaning.** A filter rule, an `unless` query or an allow entry is stored text, and stored text keeps the older reading: `KB`, `MB`, `GB` and `TB` there count in 1,024s, so a rule saved before this change that has always hidden torrents under 1 GiB still does, and **Filters** lists it as it reads: `size:<1GiB`. Lodestar now writes stored text only in bytes or in `KiB`, `MiB`, `GiB` and `TiB`, which every version reads the same way. Alerts are stored the same way: an alert made from `size:>10GB` is stored as `size:>9765625KiB` and shown as `size:>10GB`.
  - A rule you type now in **Filters** reads its units as you type them, as the search bar does: a rule typed as `size:>10GB` hides what a search for `size:>10GB` finds. The one difference: a filter rule doesn't count padding files in a torrent's size. It's stored in bytes or in `KiB` to `TiB` (`size:>9765625KiB`), and **Filters** lists it that way.
- **How Lodestar writes sizes back:** in the unit you'd type with the fewest digits: `size:>10GB`, `size:1.5GB`, `size:4GiB`, or bytes when no unit fits. A one-sided bound one byte short of (or past) a unit is written in its exclusive form: `size:<16GiB`, `size:>4GiB`, `size:<1GB`.
- **Links and API calls:** `/search?q=` reads sizes as typed. A link written before this change with `GB` in it now finds sizes about 7% smaller.
- **Fields using bytes:** `size:` (total), `largest:` (the biggest file), `piece:` (the **piece length**: torrents are shared in equal-sized pieces, and this is the size of one, e.g. `piece:16MB`).
- **Fields using plain numbers:** `files:` (file count, `files:>=10`), `year:`, `s:`, `e:`, `junk:`.

```query
size:4GB
size:>4GB
size:>=4GB
size:<700MB
size:<=700MB
size:700MB..1.5GB
size:1GiB..<4GiB
size:..2GiB
size:1GB..
size:1.5G
size:>10GiB
largest:>2GB
piece:16MB
files:>=10
files:1
year:>=2015
```

```query-fail
files:1KB => can't read
size:5..1 => range runs backwards
```

**Source:** `crates/search/src/query.rs`: `Units` (`Typed` for the search bar, links and the API; `Stored` for saved rules, `unless` queries, allow entries and alerts), `NumField::reads_typed_units` (only `size:` and `largest:`), `NumField::is_count` (no units on `files:`, `year:`, `s:`, `e:`, `junk:` and the swarm counts), and `range`. Unit tests `typed_units_count_in_thousands_on_size_and_largest`, `stored_reading_is_the_default_and_unchanged`, `stored_rule_size_under_1gb_still_matches_under_1gib`, `stored_text_means_the_same_to_every_parser`, `sizes_print_in_iec_units` and `typed_text_echoes_decimal_sizes`. Range edges against a full scan: `crates/search/tests/files.rs` (`size_ranges_match_a_scan_at_every_bucket_edge`). The API parses `q` with `Units::Typed` (`request_ast` in `crates/api/src/search.rs`).

### Shares of a torrent

`cat:` measures what share of a torrent's **files** are of a kind, and `bytes:` what share of its **bytes**. The kinds are `video`, `audio`, `image`, `document`, `ebook`, `archive`, `disc`, `software`, `subtitle` and `other`.

| You write | Means |
|---|---|
| `cat:video` | has at least some video |
| `cat:video>=80%` | at least 80% of the files are video |
| `cat:software=0` | no software at all |
| `cat:audio=10..50` | between 10% and 50% |
| `bytes:video>90%` | more than 90% of the bytes are video |
| `bytes:software<=5%` | no more than 5% of the bytes |

Shares run 0–100. A kind that isn't in the list gives an error that lists the valid kinds.

```query
cat:video
cat:video>=80%
cat:software=0
cat:audio=10..50
bytes:video>90%
bytes:software<=5%
```

```query-fail
cat:robots => cat: expects a category: video, audio, image, document, ebook, archive, disc, software, subtitle, other
cat:video>=120% => cat: shares run 0–100%
```

**Source:** `share` in `crates/search/src/query.rs` (a bare kind means 1–100%; the kinds are `lodestar_classify::Category::ALL`). The index writes a share only when it isn't 0 (`cat_count` and `cat_bytes` in `crates/search/src/schema.rs`).

## Dates

`discovered:` is when Lodestar first saw the torrent. `age:` is the same field.

| You write | Means |
|---|---|
| `discovered:<7d` | in the last 7 days |
| `discovered:>2w` | more than 2 weeks ago |
| `discovered:2026-01-01` | on that day (UTC) |
| `discovered:2026-01-01..2026-03-31` | between those days, both included |
| `discovered:>2026-01-01` | after that day |
| `discovered:<2026-01-01` | **not supported**: `<` takes an age such as `<7d`. Write `discovered:..2025-12-31` instead |
| `discovered:..2026-03-31`, `discovered:2026-01-01..` | open-ended |

Ages use `m` or `min` (minutes), `h`, `d`, `w`, `mo` (30 days) and `y` (365 days): `30m`, `6h`, `7d`, `2w`, `3mo`, `1y`. An age is at most 200 years.

Ages stay relative. An alert with `discovered:<7d` always means "the last 7 days from now", not the week you created it. Dates are in UTC.

```query
discovered:<7d
discovered:<30m
discovered:<6h
discovered:>2w
discovered:<3mo
discovered:>1y
discovered:2026-01-01
discovered:2026-01-01..2026-03-31
discovered:>2026-01-01
discovered:..2026-03-31
discovered:2026-01-01..
```

```query-fail
discovered:<2026-01-01 => can't read
discovered:soon => can't read
discovered:2026-13-01 => can't read
discovered:2026-03-31..2026-01-01 => range runs backwards
```

**Source:** `date_range` and `duration` in `crates/search/src/query.rs` (the age units and the 200-year cap); an age is resolved against the search's clock each time it compiles (`resolve` in `crates/search/src/compile.rs`), so a saved search's age stays relative. Unit test `fields_and_values`.

## Swarm health

Lodestar asks public trackers and the DHT how many people share each torrent (a **scrape**). These fields filter on what they last said:

| You write | Means |
|---|---|
| `seeders:>=5` | at least 5 seeders (people with the whole torrent) |
| `leechers:>0` | someone is downloading it |
| `trackers:>=3` | at least 3 trackers report people sharing it |
| `dht:>100` | the DHT estimates more than 100 people (seeds and peers together) |
| `seen:<24h` | Lodestar saw it active in the last 24 hours |
| `time:22:00..02:00` | discovered between 22:00 and 02:00 |

- **Never scraped matches no range.** A torrent Lodestar hasn't scraped yet has no counts, which isn't the same as 0: `seeders:0` and `seeders:<5` leave it out too.
- `seeders:`, `leechers:`, `trackers:` and `dht:` take plain numbers, with the same ranges as [sizes and counts](#sizes-counts-and-shares).
- `seen:` takes ages and dates, the same as `discovered:`. "Seen" means the last time the torrent showed up in the DHT or answered a scrape.
- `time:` is a time of day (`HH:MM`) of the discovered date. A range can wrap past midnight, as in `22:00..02:00`. An hour alone covers the whole hour: `time:22` is 22:00 to 22:59. It reads the time in the zone the search names (`tz`, minutes east of UTC, −840 to 840, in the API). Without one, the time is UTC. The app doesn't send your zone yet.
- A swarm a tracker exaggerates (fake seeding) doesn't count that tracker's numbers. If only the DHT is left, its estimate stands in.

```query
seeders:>=5
seeders:5..50
leechers:>0
trackers:>=3
dht:>100
seen:<24h
seen:>2w
seen:2026-01-01..2026-03-31
time:22:00..02:00
time:09:00..17:30
time:22
seeders:>=5 | trackers:>=3
```

```query-fail
time:25:00 => time: expects a time of day or range like 22:00..02:00
seeders:>=5x => can't read
```

You can also **sort** by `seeders`, `leechers`, `trackers` or `seen` (most first, or `+` for fewest first). Torrents never scraped always come last.

**Source:** these fields read the store's hot columns, not the index (`NumField::is_hot` in `crates/search/src/query.rs`; `FastRange::Hot` and `FastRange::TimeOfDay`, which reads `discovered`, in `crates/search/src/filter.rs`). `time_range` parses `time:`, and `tz_param` in `crates/api/src/search.rs` checks `tz` (`bad_tz`). Tests in `crates/search/tests/query.rs`: `swarm_filters`, `time_of_day`, `lifted_swarm_clauses_match_clauses_in_the_query` and `swarm_sorts_put_never_scraped_last`. A never-scraped torrent holds the hot columns' `NEVER` value, which no range matches.

## Files inside torrents

`file:` asks about a single file. `file:(ext:flac size:>50MB)` finds torrents that contain **one file** that is both FLAC and over 50 MB. That's different from `ext:flac size:>50MB`, which can match a torrent with a small FLAC and a large video.

```query
ext:flac size:>50MB
file:(ext:flac size:>50MB)
file:(name:"big buck bunny" ext:mkv)
file:soundtrack
file:"big buck bunny"
file:(ext:mkv | ext:mp4)
```

```query-fail
file:(title:squirrel) => file:(…) takes
file:(files:>3) => file:(…) takes
```

- Inside the brackets you can use words, phrases, prefixes, fuzzy words, `name:`, `path:`, `ext:`, `size:` and the operators `AND`, `|`, `-`, brackets.
- Other fields (`title:`, `res:`, `files:`) are errors there, since they describe a torrent, not a file.
- Without brackets, `file:word` takes one word or one quoted phrase.
- Results of a `file:` search list their **matched files**.
- By default the file index is "smart": it covers every file of torrents with up to 1,000 files, and the larger files (5 MB or more) and non-"other" kinds of bigger packs. Small junk files in very large packs aren't searched here, though `path:` still covers them.
- **An extension on its own is the exception.** `file:(ext:jpg)`, `file:(ext:jpg,png)` and `file:(ext:jpg | ext:png)` work like `ext:` and check every file, including hidden files and the small files the smart index leaves out. A torrent found only through such a file shows no matched files, and `-file:(ext:exe)` leaves out a torrent whose only `.exe` is hidden or one of those small files, too. Add a second condition, such as `file:(ext:jpg size:>1MB)`, and the clause asks about one file again, through the file index.

**Source:** `file_clause_ok` in `crates/search/src/files.rs` decides what `file:(…)` takes (`file` in `crates/search/src/query.rs` reports the error); the smart mode's bounds are `SMART_ALL_FILES` (1,000) and `SMART_MIN_SIZE` (5 MiB) in the same file. The lone-extension case is `torrent_level` in `crates/search/src/compile.rs`. Tests: unit test `file_clauses` in `query.rs`, and `crates/search/tests/files.rs` (`one_atom_extension_clauses_cover_every_file_and_words_stay_on_the_file_index`, `size_ranges_match_a_scan_at_every_bucket_edge`).

## Pasting a hash or magnet link

Paste a 40-character info hash or a magnet link in the box and you get that exact torrent.

```query
0123456789abcdef0123456789abcdef01234567
magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Example
hash:0123456789abcdef0123456789abcdef01234567
```

- Upper or lower case both work (`0123456789ABCDEF0123456789ABCDEF01234567` is read the same).
- Only the `btih` hash is used. A magnet link without a 40-digit hex `btih` is an error.
- `hash:` and `magnet:` can be written explicitly too. A 32-character base32 hash isn't read yet.
- If the torrent is Adult and Adult is hidden, you get "not found" (see [Adult](#hidden-torrents-and-adult)).

```query-fail
hash:abc => hash: expects 40 hex digits
magnet:?xt=urn:btih:abc => magnet link without a btih hash
```

**Source:** `bare_hash` and `FieldKind::Hash`/`FieldKind::Magnet` in `crates/search/src/query.rs` (a bare word is a hash only when it is exactly 40 hex digits, or a magnet link with such a `btih`); unit test `fields_and_values`. The Adult case is `load` in `crates/api/src/torrents.rs` (`404 adult_hidden`).

## Same payload under another name

`sig:` finds **clones**: torrents with exactly the same files, whatever they're called. The **payload signature** is a short code worked out from the sizes of a torrent's files (not their names or order, and leaving out padding files). Two torrents with the same signature almost always hold the same data. The exception is a small payload, or one made only of round sizes (one small file, say), which unrelated torrents can share by chance.

```query
sig:7a9f3c12dd0e44b1
sig:0123456789abcdef0123456789abcdef01234567
-sig:7a9f3c12dd0e44b1
```

- Give it a signature (16 hex digits) or the info hash of a torrent (40 hex digits, or a magnet link). With a hash, you get that torrent and every torrent with the same payload.
- A torrent with no content files has no signature: by hash, it finds only itself.
- After an upgrade, Lodestar fills in the signature of torrents it already had in the background. Until that's done, `sig:` finds only the torrents done so far, and the results say they may be incomplete.
- An alert with `sig:` and a pasted hash waits for that background work for new torrents, then catches up on the ones it missed. While the work runs, an unverified item that becomes a verified torrent is a new match only if the pasted hash's torrent is already done. Otherwise that one match is missed.

A shortened signature is an error, so a typo never quietly finds nothing:

```query-fail
sig:7a9f3c12 => use all 16 hex digits of a payload signature
```

**Source:** `sig_value` and `SIG_DIGITS` (16) in `crates/search/src/query.rs`, unit test `sig_takes_a_signature_or_an_info_hash`; resolving a pasted hash is `SamePayload` in `crates/search/src/compile.rs`. The background fill and its "may be incomplete" report are tested in `crates/search/tests/payload_sig.rs` (`the_backfill_resumes_after_a_restart_and_reports_sig_partial_meanwhile`, `an_alert_waits_for_the_backfill_and_loses_no_clone`).

## Finding a release by its catalogue ID

An **identification source** is a plugin that matches a release to an entry in a catalogue such as IMDb or MusicBrainz. When one has matched a torrent, you can search by that entry's ID, and `title:` also finds the catalogue's titles: its main title and its other titles (other languages, other spellings), up to eight in all.

| Field | Catalogue | Example |
|---|---|---|
| `imdb:` | IMDb title | `imdb:tt0111161` |
| `tmdb:` | TMDB (The Movie Database) | `tmdb:278` |
| `tvdb:` | TheTVDB | `tvdb:81189` |
| `anidb:` | AniDB | `anidb:4563` |
| `anilist:` | AniList | `anilist:1535` |
| `mbid:` | MusicBrainz (a UUID) | `mbid:a74b1b7f-71a5-4011-9441-d0b5e4122711` |
| `olid:` | Open Library | `olid:OL45W` |
| `igdb:` | IGDB (games) | `igdb:1942` |
| `discogs:` | Discogs release or master | `discogs:r249504` |
| `steam:` | Steam app | `steam:620` |
| `wikidata:` | Wikidata item | `wikidata:Q42` |

```query
imdb:tt0111161
imdb:111161
tmdb:278,680
type:tv tvdb:81189
-imdb:tt0111161
wikidata:q42
```

- Write the ID as the catalogue does. Small differences are fine: `imdb:111161` is `imdb:tt0111161`, and letters can be in either case.
- These fields find nothing until an identification source is set up and has matched torrents. Lodestar uses a source's answers only when its terms allow passing them on.
- Answers never apply to private torrents, to anything that arrived through a private source, or to Adult torrents.
- Filter rules can't use these fields.
- Apps that search Lodestar through Torznab (Sonarr, Radarr and the like) can send IMDb, TMDB and TVDB IDs. A torrent matching any one of the IDs they send is found.

An ID in the wrong form is an error:

```query-fail
imdb:nm0000151 => expects an IMDb title id like tt0111161
tmdb:abc => tmdb: expects a number
mbid:abc => mbid: expects a MusicBrainz id (a UUID)
olid:abc => olid: expects an Open Library id like OL123M or OL45W
discogs:abc => discogs: expects a Discogs id like r123 or m45
wikidata:abc => wikidata: expects a Wikidata item like Q42
```

**Source:** `id_value` and `tag_help` in `crates/search/src/query.rs` (`TagKey::IDS` lists the eleven fields); `crates/search/tests/enrichment.rs` (`only_served_answers_are_indexed`, `identify_skips_adult_and_unrecorded_documents`, `at_most_eight_titles_are_indexed_ranked`, `id_fields_parse_print_and_stay_out_of_filter_rules`). A filter rule with one of these fields is refused with `provenance_in_rule` (`query` in `crates/api/src/filters.rs`, through `Node::mentions_provenance`).

## Regular expressions

A pattern between slashes matches anywhere in the torrent's name. `name:/…/` is the same thing (write `name:` in lowercase).

```query
/S0[1-9]E\d+/
name:/(720|1080)p/
show /s\d\de\d\d/
-/\bcam\b/
/AC\/DC/
/\"live\"/
```

- **Case doesn't matter**, as in the rest of search: `/S01E02/` finds `s01e02`. Start with `(?-i)` to match case exactly.
- **The syntax** is the usual one (character classes, `|`, `*`, `+`, `{2,4}`, `\d`, `\w`, `\b`), without look-around or back-references. Write a `/` inside the pattern as `\/` and a quote as `\"`.
- **Where a pattern starts and ends.** A `/` starts a pattern only when text follows it straight away (not a space or `)`), and the closing `/` must come before a space, a parenthesis, a quote, `|` or the end of the search. A bare quote before the closing `/` makes them plain text too. Otherwise, or when there's no closing `/`, the slashes are plain text: `tv / movies / 1080p`, `/usr/bin`, `/usr` and `movies /2023` are words.
- **Limits** keep patterns from slowing every search: at most 4 patterns in one search, each at most 512 bytes, nested at most 16 deep, with repeat counts up to 100 and classes small enough to match quickly. A pattern over a limit is refused with the reason.
- **Lodestar first narrows by the pattern's three-letter pieces and by the words next to it**, then checks each remaining name. A word or a quoted phrase in the same search means only names with it are checked, and a `-word` means names with that word aren't: `show /s\d\de\d\d/` checks only names with "show" in them. A word on the other side of `|` doesn't narrow (`show | /x/`), and neither do filters such as `res:`, `ext:`, `size:` or `seeders:` beside a pattern. A pattern with no such piece and no word beside it (`/.+/`, `/\d/`) checks every name, so it's slower. To make a pattern faster, add a word next to it or give it a longer piece of plain text.
- **All the patterns in one search share 2 seconds**, planning included. The facet counts and the "try removing" suggestions for that search reuse what the search already checked, so they agree with its count however much later they load. For those suggestions, a search that finds nothing also checks the names the words next to the pattern ruled out, within the same 2 seconds. If that doesn't fit, the search's own answer is unchanged, and a suggestion that needs those names shows no count. When the 2 seconds run out, the search stops and shows what it had found by then. The results page then says "Stopped after 2 s", and the count and the filter counts are marked "≈": the count can be too low, or too high when the pattern excludes (`-/x/`). Narrow the pattern for a full count. Lodestar checks only a few pattern searches at a time, about half your processor's cores (up to 4), so other work keeps running. While others are being checked, yours waits its turn, and that wait counts toward its 2 seconds.
- **Alerts with a pattern** don't skip torrents when the pattern runs out of time. The alert check tries the same torrents again a minute later, then waits twice as long after each further stop, up to an hour, so their new matches arrive late. Other alerts aren't held up. If it keeps running out of time, the log says so once an hour: "An alert's regex ran out of time; its new matches wait for the next check" (the `search.percolate_regex_stopped` event). Narrow the pattern to fix it.
- **Exports never come out short:** exporting a search whose pattern runs out of time fails with "This search took too long to check every /regex/ match". Narrow the pattern and export again.
- Filter rules can't use patterns: a rule with `/…/` is refused when you save it (`provenance_in_rule`).
- **Responses say when a pattern stopped.** A search response carries `stopped: true` and `stopped_after_secs` (the budget, 2), and its `total` counts only what was checked in time. That flag is separate from `total_approx`, which marks a sampled count. A facet that a stopped pattern cut short carries its own `stopped`.

A pattern the checks refuse is a `query_syntax` error whose `reason` is one of these codes, and whose `start` and `end` mark the pattern. For the codes from the pattern itself (all but `regex_too_many`), the message also ends with the code in brackets. An empty `//` and a capitalised field before a pattern (`Name:/x/`) are ordinary parser errors with no `reason`:

| Reason | Refused when | Limit |
|---|---|---|
| `regex_empty` | the pattern is empty (`//` is the parser's own "empty regex" error) | |
| `regex_too_long` | the pattern is too long | 512 bytes |
| `regex_syntax` | it isn't a valid pattern, including look-around and back-references | |
| `regex_too_deep` | groups and classes nest too deep | 16 levels |
| `regex_too_many_nodes` | it has too many parts | 256 syntax nodes |
| `regex_repeat_too_large` | a repeat count is too big, or nested counts multiply past the limit | 100; product 1,000 |
| `regex_alternation_too_wide` | one `\|` list has too many branches | 32 |
| `regex_class_too_large` | its classes cost too much to fold for case, or one class is too big | 4,600,000 fold units; 4,096 ranges |
| `regex_too_large` | its estimated compiled size is too big | 50,000 |
| `regex_flag_not_allowed` | it sets a flag other than `i` (`m`, `s`, `x`, `u`, `U`, `R`) | |
| `regex_too_many` | the search has a fifth pattern | 4 per search |

```query-fail
/S0[1-9/ => regex_syntax
/(?s)a/ => regex_flag_not_allowed
/a1/ /a2/ /a3/ /a4/ /a5/ => at most 4 /regex/ terms
/(?=a)b/ => regex_syntax
/a{101}/ => regex_repeat_too_large
/(a{50}){50}/ => regex_repeat_too_large
/a|b|c|d|e|f|g|h|i|j|k|l|m|n|o|p|q|r|s|t|u|v|w|x|y|z|0|1|2|3|4|5|6/ => regex_alternation_too_wide
/\p{Any}\p{Any}\p{Any}/ => regex_class_too_large
/\w{70}/ => regex_too_large
/((((((((((((((((((a))))))))))))))))))/ => regex_too_deep
// => empty regex
Name:/x/ => write name:/…/ in lowercase for a /regex/
```

A server can also refuse every pattern: with its trigram index turned off (the `search.trigram` setting, a low-resource mode), any search with a `/…/` term is a `query_syntax` error whose `reason` is `regex_off`. That refusal is about the server, not the pattern, so it gives no `start` and `end`; searches without a pattern are answered as usual (`docs/decisions/2026-12-11-X-trigram-switch.md`).

**Source:** the literal's edges are `regex_literal` in `crates/search/src/query.rs`, and the cap is `MAX_REGEX_CLAUSES` (4) there. The limits and reason codes are `crates/search/src/regex.rs` (`MAX_PATTERN_BYTES`, `MAX_DEPTH`, `MAX_AST_NODES`, `MAX_REPEAT`, `MAX_REPEAT_PRODUCT`, `MAX_ALTERNATION`, `MAX_FOLD_COST`, `MAX_CLASS_RANGES`, `MAX_COMPILED_WEIGHT`, `Reason::code`; patterns are case-insensitive by default, `CASE_INSENSITIVE`). The trigram prefilter and the verifier are `crates/search/src/regex_verify.rs`: the shared 2-second budget is `VERIFY_BUDGET`, and a name longer than 96 bytes always reaches the verifier, since the prefilter indexes only a name's first `TRIGRAM_PREFIX_BYTES` (`crates/search/src/doc.rs`). The concurrent-verify pool is `crates/search/src/regex_permit.rs` (half the cores, 1 to `MAX_PERMITS` 4). The alert retry is `REGEX_BACKOFF` (60 s doubling to 3,600 s) and `REGEX_WARN_EVERY` in `crates/lodestar/src/percolator.rs`. The response fields are `stopped` and `stopped_after_secs` in `crates/api/src/dto/search.rs` (`docs/decisions/2026-12-05-RX-2.md`). Tests: `crates/search/tests/regex.rs` (`bad_regexes_are_refused_with_their_code_and_place`, `slashes_delimit_a_regex_only_where_a_pattern_can_start_and_end`, `a_query_holds_at_most_four_regexes`, `every_clause_of_a_search_shares_one_regex_budget`, `a_stopped_verify_is_reported_and_answers_consistently`, `a_verify_with_no_permit_stops_at_once_and_is_reported`), `crates/search/tests/regex_plan.rs` (golden plans, and `the_worst_accepted_cases_are_cheap_and_one_more_step_is_refused`), the API's `too_many_regexes_give_their_reason` (`crates/api/src/search.rs`) and the percolator's `a_regex_stop_is_logged_at_most_hourly_and_backs_off`.

## How results are ranked

Order **by relevance** is the default. Other sorts are `discovered`, `size`, `files`, `seeders`, `leechers`, `trackers` and `seen`, each ascending or descending.

Relevance works in two steps, so a search stays fast even when millions of torrents match:

1. Lodestar scores every match by how well your words match the name and the file paths (the usual text-search formula, called BM25), and keeps the best 200.
2. Those 200 are scored again with two bonuses: one for words found in the name, and a larger one for words found in the resolved title. Then each score is multiplied by a few small factors, and they are shown in that order:
   - **Seeders:** more seeders, a little higher (`1 + 0.2 × ln(1 + seeders)`). A torrent never scraped counts as 1 seeder.
   - **Freshness:** a torrent not seen active recently slips, halving its edge every 30 days, but never below 75%.
   - **Trackers:** up to 10% more for torrents several trackers report.
   - **Junk:** a junk score of 100 halves the score.
   - **Fake seeding:** a swarm flagged as fake seeding keeps 20% of its score.

What this means for you:

- Matches in the name or title tend to come before matches that only appear in a file path.
- Within a group of 200, the order is exact. Between groups, it is approximate: a torrent that would score higher on the second step stays in its own group. Scrolling down never repeats or skips a row.
- Text comes first: the factors are small next to the text score, so they mostly reorder results that match about equally well.
- An administrator can change the factors in `config.toml` (`[ranking]`).
- To see how a result's score was made, add `explain=1` to an API search (first page only). The response then has an `explain` block: for each result, its text score and every factor it was multiplied by.
- The plan in `docs/architecture.md` §8 also names a phrase and proximity bonus, an exact-name bonus and a cap on file-only matches. **They aren't part of ranking yet**: `explain` reports them as null.

The exact formula, every weight and default, the tie-break and the relevance gate that keeps ranking honest are in [`relevance.md`](relevance.md).

**Source:** `crates/search/src/index.rs` (`RankWeights`, `Priors::apply`, `rerank`, `RERANK_WINDOW`), `crates/search/src/lease.rs` (the windows a cursor pages through) and `crates/search/src/explain.rs`; the sort names are `sort_param` in `crates/api/src/search.rs`.

## Plurals fallback

If your search finds **fewer than 10** torrents, Lodestar tries again, allowing each word to match by its plural/singular form in the **title**. `bunnies` finds *Big Buck Bunny*, and `bunny` finds a title that only says *Bunnies*. The stemming is deliberately light: it undoes `-s`, `-es` and `-ies`, plus the possessive, and it leaves `-ing`, `-ed` and short words (`bus`, `gas`) alone, so unrelated titles don't merge.

- Matches found only by the fallback score far lower than exact ones, so they usually rank below them when you sort by relevance. Under other sorts (discovered, size, files) they mix in with the exact matches.
- It applies to plain words and `title:` words. It does not apply to quoted phrases, `name:`, `path:`, prefixes or fuzzy words.
- It never widens a `-` exclusion.
- If a search already finds 10 or more, the fallback never runs.

**Source:** `STEM_FALLBACK_BELOW` (10) in `crates/search/src/index.rs`; the stemmer is `crates/search/src/stem.rs`, and `with_stem` in `crates/search/src/compile.rs` adds the stem as an alternative, scored as the constant `STEM_SCORE` (0.25, `crates/search/src/schema.rs`), for an unfielded or `title:` word only. Tests: `plurals_match_through_the_title_stem_as_a_fallback` in `crates/search/tests/index.rs`, and the stemmer's unit tests.

## Counts, pages and "reload"

### Counts

- Up to 100,000 matches the count is always exact: "1,284 results".
- Above that, Lodestar may sample the index and show an estimate, marked with "≈" (for example "≈ 2.4M"). A count is estimated only when the sample says there are more than 200,000 matches; below that it is counted exactly. The estimate's typical error is under 1% (about 0.9% at 200,000 matches, less above), and segments of up to 65,536 torrents are always counted whole.
- You can ask for the exact number (`exact=1` in the API). The server counts every match with a 5-second limit; if it runs out of time, the estimate stays.

**Source:** `crates/search/src/count.rs` (`EXACT_UP_TO`, `STRATA`, `SHARE`, `SAMPLE_ABOVE` and the tolerance in its header); `EXACT_BUDGET` (5 s) in `crates/search/src/lease.rs`. The search bench checks estimates against four standard deviations (`bench/src/bin/search-bench.rs`).

### Pages

Each page ends with a **cursor**, a code you send back to get the next page. It pins the exact version of the index your first page used, so when new torrents arrive while you scroll, rows don't repeat or vanish.

### Why results can say "reload"

That pinned version is kept for **10 minutes after you last used it**, and at most **1 hour**. If it is gone when you ask for the next page, you see *"These results changed or expired; reload the search."* Reasons:

- you left the page open for more than 10 minutes;
- you've been scrolling for over an hour;
- Lodestar restarted;
- the server has many other searches and evicted yours (it keeps at most 1,024 in total and 64 per session).

Reload runs the search again from the top on the current index. The same search sent with a cursor from another query, sort or hidden setting is a different error ("That cursor belongs to another search").

Paging by offset works to 10,000 results (past that, `400 window_too_deep`); paging with the cursor has no such limit. A page holds 50 results unless the API asks for up to 200.

**Source:** `LeaseConfig` in `crates/search/src/lease.rs` (`ttl` 600 s, `max_age` 3,600 s, `max_leases` 1,024, `per_client` 64); cursors in `crates/search/src/cursor.rs`; `MAX_WINDOW` (10,000) and `MAX_LIMIT` (200) in `crates/api/src/search.rs`, with the `cursor_expired` and `bad_cursor` errors. Tests: `crates/search/tests/query.rs` (`relevance_pages_past_the_window_stay_consistent`, `reranked_pages_follow_the_full_order`) and `crates/search/src/lease/tests.rs`.

## Errors

A search that can't be read isn't ignored or guessed at: you get an error with the part of the query it is about highlighted.

- **Unknown field names:** `resolvd:files` says *unknown field resolvd: (did you mean resolved:?)* when the name has three letters or more and is one typo from a real field name of three letters or more. A word with a colon that isn't close to any field is searched as plain text (`re:zero` finds *Re:Zero*). So is a name with a capital letter or over 16 characters.
- **A value that can't be read:** `size:big` → *can't read "big" as a number or range*. `type:cartoon` lists the types that exist.
- **Ranges the wrong way round:** `size:5..1` → *range runs backwards*.
- **Brackets and quotes:** `missing ')'`, `unexpected ')'`, `unclosed quote`, `empty parentheses`.
- **Operators:** `NEAR joins words or phrases`, `use one NEAR distance per chain`, `NEAR distance must be 1–50`.
- **Prefixes:** `prefixes need at least 2 letters`, `'*' only works at the end of a word`.
- **Fuzzy:** `fuzzy terms need at least 3 letters`.
- **Not built yet:** see the next-to-last section.

### How an error arrives

The API answers a query it can't read with `400` and the code `query_syntax`. The error names `q` as its `field`, gives the parser's `message`, and gives `start` and `end`, the byte range of the query the message is about. A refused `/…/` pattern also gives a `reason` ([the regex codes](#regular-expressions)). The same parser reads a filter rule's query, which a rule refuses with its own `query_syntax`, the message prefixed "The query doesn't parse:".

### Every message the parser gives

| Message | When | Example |
|---|---|---|
| `query longer than 2048 bytes` | the query is too long | unit test `limits` |
| `more than 64 clauses` | over 64 words, phrases, fields and patterns; each word of a phrase inside NEAR counts | unit test `limits` |
| `nested deeper than 16` | brackets inside brackets, 17 deep | below |
| `query ends early` | the query ends after an operator | `big AND` |
| `operator without a term before it` | `AND`, `OR`, `\|` or `NEAR` with nothing before it | `OR big` |
| `unexpected ')'`, `missing ')'`, `empty parentheses`, `unclosed quote`, `empty phrase` | brackets and quotes | below |
| `NEAR distance must be 1–50`, `NEAR joins words or phrases`, `NEAR terms must be in the same field`, `use one NEAR distance per chain`, `NEAR joins at most 16 words` | NEAR | below |
| `unknown field X: (did you mean Y:?)` | a field name one typo from a real one | `resolvd:files` |
| `X: needs a value` | a field with nothing after the colon | `size:` |
| `prefixes need at least 2 letters`, `'*' only works at the end of a word` | prefixes | `c*`, `big*bunny` |
| `fuzzy terms need at least 3 letters` | fuzzy words | `~ab` |
| `can't read "…" as a number or range`, `can't read "…" as a date, range or age like <7d`, `range runs backwards` | numbers, sizes and dates | `size:big` |
| `X: expects one of …` | `type:`, `has:`, `resolved:`, `adult:`, `network:` | `type:cartoon` |
| `X: can't read "…"` | `res:`, `hdr:`, `codec:`, `audio:`, `lang:`; `group:` only past 64 bytes | `codec:a$b` |
| `X: expects a number`, `X: expects an IMDb title id like tt0111161` and the other ID forms | catalogue IDs | `tmdb:abc` |
| `X: expects extensions like mkv,mp4` | `ext:` | `ext:mk_v` |
| `X: expects yes or no` | yes/no fields | `private:maybe` |
| `hash: expects 40 hex digits`, `magnet link without a btih hash` | hashes | `hash:abc` |
| `X: use all 16 hex digits of a payload signature, or paste an info hash (40 hex digits)` | `sig:` | `sig:7a9f3c12` |
| `X: expects a category: …`, `X: shares run 0–100%` | `cat:`, `bytes:` | `cat:robots` |
| `X: expects a time of day or range like 22:00..02:00` | `time:` | `time:25:00` |
| `X: expects yes, no or imported`, `X: expects source ids like nyaa,dht …` | `verified:`, `source:` | `verified:maybe` |
| `file:(…) takes words, phrases, name:, path:, ext: and size:` | another field inside `file:(…)` | `file:(files:>3)` |
| `empty regex`, `write name:/…/ in lowercase for a /regex/`, `regex: … (<reason>)`, `Use at most 4 /regex/ terms in one search.` | patterns | [Regular expressions](#regular-expressions) |
| `X: arrives with …` | a field the plan has but the code doesn't yet; no field uses it today | |

Examples that fail:

```query-fail
resolvd:files => unknown field
size:big => can't read
size:5..1 => range runs backwards
type:cartoon => expects one of
resolved:plugin => expects one of
big*bunny => only works at the end
c* => at least 2 letters
~ab => at least 3 letters
(big buck bunny => missing ')'
big buck bunny) => unexpected ')'
() => empty parentheses
"big buck bunny => unclosed quote
"" => empty phrase
big NEAR/51 bunny => NEAR distance must be
big NEAR (bunny | squirrel) => NEAR joins words
big NEAR/3 bunny NEAR/4 buck => one NEAR distance
name:big NEAR path:bunny => NEAR terms must be in the same field
"a b c d e f g h i" NEAR "j k l m n o p q" => NEAR joins at most 16 words
(((((((((((((((((a))))))))))))))))) => nested deeper than 16
big AND => query ends early
big | => query ends early
OR big => operator without a term before it
size: => size: needs a value
source:a/b => source: expects source ids like nyaa,dht
```

Searched as plain words instead (no error):

```query
re:zero
rs:1080p
Size:>4GB
```

### Other errors a search can return

| Code | Status | When |
|---|---|---|
| `query_syntax` | 400 | the query can't be read (above) |
| `repeated_parameter`, `bad_parameter` | 400 | a GET parameter sent twice, or a value of the wrong type |
| `bad_json`, `bad_body` | 400 | a POST body that isn't JSON, or can't be read |
| `q_and_ast` | 400 | both `q` and an AST were sent |
| `invalid_ast` | 400 | an AST the parser could never produce |
| `ast_needs_post` | 400 | an AST sent with GET |
| `unknown_sort`, `unknown_collapse`, `bad_tz` | 400 | a `sort`, `collapse` or `tz` (−840 to 840) it doesn't know |
| `cursor_and_offset`, `window_too_deep` | 400 | both `cursor` and `offset`, or `offset + limit` past 10,000 |
| `bad_cursor` | 400 | a cursor this server didn't give out, or one from another search |
| `cursor_expired` | 410 | the cursor's pinned results are gone ([reload](#why-results-can-say-reload)) |
| `explain_first_page`, `explain_collapse` | 400 | `explain` with a cursor, an offset above 0 or `collapse=group` |
| `search_timeout` | 503 | the search ran past 10 seconds |
| `search_busy` | 503 | no search slot came free within 2 seconds; `Retry-After: 2` |
| `search_cancelled`, `search_disabled` | 503 | the client went away, or search is turned off |
| `adult_hidden` | 404 | a torrent's own page (`/torrents/{hash}`) for an Adult torrent while Adult is hidden |
| `regex_stopped` | 422 | an export whose pattern ran out of time |
| `provenance_in_rule` | 400 | a filter rule with `verified:`, `source:`, `network:`, `sig:`, a catalogue ID or a `/…/` pattern |

**Source:** every message above is an `err(…)` or `ParseError` in `crates/search/src/query.rs` (limits `MAX_QUERY_BYTES`, `MAX_CLAUSES`, `MAX_DEPTH`); unit tests `helpful_errors` and `limits`, and the property test `most_generated_queries_parse` in `crates/search/tests/query_props.rs`. The API codes are in `crates/api/src/search.rs` (`parse_error`, `request_ast`, `sort_param`, `collapse_param`, `tz_param`, `search_timeout` with `SEARCH_BUDGET` 10 s, `search_busy` with `SEARCH_SLOT_WAIT` 2 s and `BUSY_RETRY`, `search_error`), `crates/api/src/extract.rs` (the request-level codes), `crates/api/src/torrents.rs` (`adult_hidden`), `crates/api/src/export.rs` (`regex_stopped`) and `crates/api/src/filters.rs` (`query`, `provenance_in_rule`). The OpenAPI document (`/openapi.json`) lists each route's codes.

## Where results come from

Three fields select results by where Lodestar found them and how sure it is of them.

| Field | Values | Meaning |
|---|---|---|
| `verified:` | `yes`, `no`, `imported` | `yes`: Lodestar fetched the torrent's metadata itself and checked it against its hash. `imported`: its metadata came from another indexer's database you imported, and Lodestar hasn't checked it against its hash. `no`: a source reported it, but Lodestar hasn't checked its metadata yet. `true` and `1` also mean `yes`; `false` and `0` mean `no` |
| `source:` | source IDs, such as `dht` or `nyaa` | the source that found it. An ID no source has finds nothing |
| `network:` | `bt`, `bt-i2p`, `ed2k`, `ipfs`, `usenet` | the network it lives on. `bt` is ordinary BitTorrent |

Each field takes several values separated by commas, and matches any of them.

```query
verified:yes
verified:no
verified:yes,imported,no
source:dht
source:dht,nyaa
network:bt
network:bt-i2p
-source:nyaa
```

**Unchecked results are hidden by default.** Every search adds `verified:yes,imported` unless your query mentions `verified:` itself. So you see checked and imported results, and not ones that a source only reported. To include them, write `verified:yes,imported,no`. To see only them, write `verified:no`. A query that mentions `verified:` anywhere is left alone.

Filter rules can't use `verified:`, `source:` or `network:`: a rule with one is refused when you save it (`provenance_in_rule`).

```query-fail
verified:maybe => verified: expects yes, no or imported
network:web => network: expects one of bt, bt-i2p, ed2k, ipfs, usenet
```

**Source:** `Verified`, `Network`, `source_value` (`MAX_SOURCE_BYTES` 32) and `Node::without_unverified` in `crates/search/src/query.rs`, unit tests `provenance_fields` and `unverified_items_are_hidden_unless_asked_for`; `base_query` in `crates/api/src/search.rs` adds the default; `crates/search/tests/provenance.rs` (`verified_no_finds_unverified_documents_only_when_asked`).

## Hidden torrents and Adult

### Hidden by filters

Filter rules can hide torrents. You write rules in **Settings → Filters & Safety**. Hidden torrents are left out of search; this is the same as adding `hidden:no` to every search. When a search's matches include hidden ones, the results toolbar says how many ("12 hidden by filters") with a **Show** button, which adds them to the results; the API's `hidden=true` does the same. To see only hidden torrents, put `hidden:yes` in the query. A query that mentions `hidden:` anywhere is left alone, so `hidden:yes big` shows only hidden matches. `demoted:` and `flagged:` select torrents a rule pushed down or flagged.

```query
hidden:yes big
hidden:yes
```

**Source:** `Node::without_hidden` in `crates/search/src/query.rs`; `base_query` (with `Visibility::hidden`, the `hidden` parameter) and `POST /search/hidden` in `crates/api/src/search.rs`; the toolbar's count and **Show** are `web/src/lib/features/search/toolbar/ResultsToolbar.svelte`, and the screen is `web/src/lib/features/filters/screen.ts`.

### Adult

**Adult** is a kind of content (`type:adult`) with a sub-kind (`adult:scene`, `adult:vr`, `adult:photos`, …). Lodestar hides it by default (recommended). Hiding changes only what you see: Adult torrents are still stored and indexed.

While Adult is hidden:

- Plain searches, counts and filters leave Adult torrents out.
- `type:adult` and `adult:<kind>` return no results, and the answer carries a notice that Adult is hidden. `-type:adult` is not asking for Adult and gets no notice.
- Pasting the hash of an Adult torrent answers "not found" (the error code is `adult_hidden`, so the app can explain why).

```query
type:adult
adult:scene
-type:adult
```

To show Adult, turn on **Show adult content** in **Settings → Appearance**, under **Adult content**. It needs a confirmation that you are 18 or older, and it applies to the whole server, not only to you. Through the API, send the change to the settings' `content` section, with the confirmation in the same request:

```text
PATCH /settings/content
{"show_adult": true, "confirm_adult": true}
```

Without `"confirm_adult": true`, the server answers `422 adult_confirmation_required` and saves nothing. Turning it off needs no confirmation. The change applies at once, with no restart. An administrator can also set it in `config.toml` (`[content] show_adult`) or with the `LODESTAR_SHOW_ADULT` environment variable. That setting then can't be changed in the app.

> [!NOTE]
> A page cursor from before you changed the setting stops working (`400 bad_cursor`). Run the search again.

> [!NOTE]
> A torrent Lodestar hasn't classified yet (new imports, or a backfill still running) isn't hidden until it is. This is a known gap.

**Source:** `base_query` and `asks_for_adult` in `crates/api/src/search.rs` (Adult is hidden by the stored `type:adult` tag, which is why an unclassified torrent shows; the notice is `SearchNotice::AdultHidden`); `load` in `crates/api/src/torrents.rs` (`adult_hidden`); the setting's confirmation in `crates/lodestar/src/settings/content.rs` (`adult_confirmation_required`); the toggle in `web/src/lib/features/appearance/AppearanceScreen.svelte`.

## Not available yet

These are in the plan but don't work today. Each gives an error that says so, and none is silently ignored:

| Plan | Today |
|---|---|
| `resolved:plugin` | not a value; use `files`, `folder` or `structure` |

**Source:** `ResolvedVia::ALL` in `crates/classify/src/effective.rs` leaves out `Plugin`. No field in `FIELDS` (`crates/search/src/query.rs`) is a `FieldKind::Later` today.

## Limits

- A query is at most 2,048 bytes, with at most 64 clauses and brackets nested 16 deep.
- Extensions are up to 10 letters or digits. Field values (keywords) are up to 64 bytes.
- `file:` clauses are limited to the kinds listed above.
- Quoted phrases can't be empty.
- A search runs for at most 10 seconds. Past that it stops and says *This search took too long. Narrow it, then try again.* Many short prefixes ORed together (`ab* | cd* | …`) are the usual cause: use longer prefixes or add a word or filter.
- Lodestar runs a few searches at a time (8: twice its 4 search threads). When they are all busy, a new one waits up to 2 seconds, then asks you to try again in a moment.

**Source:** `MAX_QUERY_BYTES`, `MAX_CLAUSES`, `MAX_DEPTH` and `MAX_TAG_BYTES` in `crates/search/src/query.rs` (unit test `limits`); `SEARCH_BUDGET`, `SEARCH_SLOTS` and `SEARCH_SLOT_WAIT` in `crates/api/src/search.rs`; `SEARCH_THREADS` in `crates/search/src/index.rs`.
