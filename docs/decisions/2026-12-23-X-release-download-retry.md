# X-release-download-retry decisions (#1709)

- **A build's own downloads are tried again after any error,** up to 5 more times, a cut TLS connection included: zig in `release.yml`, the Dockerfile's build stage and `soak-screen.yml`, and minisign in `ci.yml`. An attempt has 30 s to connect and 300 s in all. Before, `curl --retry` repeated only timeouts and a few server errors, and 0.6.0's first aarch64 tarball job failed on a connection cut during the TLS handshake.
- **The pinned SHA-256 checks are unchanged.** A file that doesn't match still stops the build.
- **Left as they are:** `gh release download` in **update manifest**, a job made to be re-run on its own, and `freshness.yml`'s `apt-get`. The release jobs take minisign from its pinned release since X-release-publish-job.
