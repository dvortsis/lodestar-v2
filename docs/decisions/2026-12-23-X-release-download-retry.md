# X-release-download-retry decisions (PR pending)

- **A release build's download of zig is tried again after any error** (`release.yml`'s **Install zig** and the Dockerfile's build stage): up to 5 more times, a cut TLS connection included. An attempt has 30 s to connect and 300 s in all. Before, `curl --retry` repeated only timeouts and a few server errors, and 0.6.0's first aarch64 tarball job failed on a connection cut during the TLS handshake.
- **The pinned SHA-256 check is unchanged,** and runs once on what was downloaded. A file that doesn't match still stops the build.
- **Left as they are:** `gh release download` in **update manifest**, a job made to be re-run on its own, and `apt-get`.
