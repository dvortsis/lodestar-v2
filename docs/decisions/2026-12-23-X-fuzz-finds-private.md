# X-fuzz-finds-private decisions

How a fuzz job reports what it finds (runner, 2026-12-23Z; `docs/security/v1/README.md` §5). It applies to pull requests, forks' included, and to the nightly, because both run `fuzz/run-shard.sh`.

- **The public log and summary give** the target, whether it passed, how it failed (crash, memory, timeout, leak, killed) and the seconds; the summary also has the number of corpus files. The tool's own output goes to a file on the machine. The kind comes from the name libFuzzer gives the input it keeps.
- **The finding is handed over encrypted:** the kept input and the last 200 lines of output, packed and encrypted to `fuzz/findings.pem` with `openssl cms`: AES-256-GCM, which also detects a change, and RSA-OAEP with SHA-256. The build runner keeps the private key. CI holds no key, so there's no secret for a pull request to reach.
- **Up to 64 KB is printed in the log** between two marker lines, because the runner reads logs and can't download artifacts. A longer finding is uploaded as an artifact, still encrypted.
- **If encrypting fails, nothing is printed or uploaded,** and the log says so. `run-shard.sh --check` runs before the targets and fails when the certificate can't be encrypted to, so this shows up before there's a finding. It only warns when the certificate is within 90 days of expiry (it ends 2029-12-22), so a date alone never turns CI red.
- **A lost key is replaced, not recovered:** a new certificate is committed and the target run again. `fuzz/README.md` has the commands.
- **The build step's output stays public.** It compiles the targets and runs none of them.
- **A failed target's corpus isn't published either.** A corpus can already hold the input that fails, when a change breaks a parser on something found earlier. The nightly uploads and saves only the corpora of targets that passed, and drops a failed one from the cache, so it starts again from its seeds.
  - **What remains:** corpora of passing targets are public, for a day as artifacts and as long as the cache lives. One saved before a target failed can hold that input until GitHub removes the cache.
- **A finding doesn't show who made it.** The certificate is public, so anyone can encrypt to it. The runner opens findings outside the repository, in a new folder, and treats them as data. The certificate's fingerprint is pinned in a test, so replacing it takes a second, deliberate edit.
