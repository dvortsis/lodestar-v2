# X-cmp-home-guard decisions

A companion's downloads folder can't be the home folder of the account Lodestar runs under, wherever that is (runner, 2026-12-24).

## What the code does
- **Refused as a downloads folder:** the account's home folder, any folder that holds it, and any hidden folder directly in it, with everything below. An ordinary folder inside it, such as `Downloads`, is fine.
- **The home folder comes from the account's record** in `/etc/passwd` and from `HOME`: both count. Another account's isn't looked up. `/home/<user>` was refused by its path before, and still is, whoever's it is.
- **Links are followed first,** so a link to it is refused too.
- **When:** at the install, and again at every start.
- **At the install it's the refusal that's there already,** `bad_downloads`; its sentence now names hidden folders. No API or schema change.
- **The packaged service and containers are as they were:** the service's account has no home folder of its own, and a container installs no companion.

## What it doesn't cover
- An account without a record in `/etc/passwd` (one from a directory service, say) goes by `HOME` alone.
- A home folder that's mounted at a second place isn't recognised at that place.

## Size limit
`web/.size-limit.mjs`, for that sentence's extra words: the wizard's steps go from 63.98 to 64 KB (measured 63.99).

## Tests
- `crates/companions/src/supervise/limits.rs`: `a_home_folder_is_never_the_downloads_folder`.
