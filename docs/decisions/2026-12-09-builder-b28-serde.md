# B-28: serde 1.0.230 after 1.0.229 was yanked

Main CI on the merges of #1371 and #1375 went red in RustSec advisories: serde, serde_core and serde_derive 1.0.229 were yanked on crates.io after they were locked. 1.0.230 is out.

- **Fix (builder, acting as runner; blocker B-28):** every manifest that named 1.0.229 now names 1.0.230. `crates/cluster` and `crates/companions` keep their exact pins (`=1.0.230`); `crates/integrations`, `crates/sources-plugins`, `crates/update` and `fuzz` keep their caret floors. Both lockfiles move serde, serde_core and serde_derive to 1.0.230 and nothing else (`cargo update -p <crate> --precise 1.0.230`). `web/licenses/rust.json` is regenerated with `python3 .github/scripts/licenses.py` (owner §2.12); only the three version strings change.
- **Order:** this lands first; open Rust PRs bring `main` in after it, so their advisories job passes.
