# Earlier executable from the same development session

This trial used the first build labeled 0.3.0-dev.9, SHA-256 `90cf575cab0e832ce6a47ed41ae8960e084572093b6f92e155ec293f8fd25c7f`. It started at 2026-12-15T12:24:49Z. We measured 8,400 jobs under the same tuned LinuxKit configuration as the [packaged build](../). The raw data and [report](Bolt-benchmarks.html) are available here for comparison.

Bolt led 43/44 against Kiri Lite and 44/44 against Docker. On the four-client no-op API test, Kiri recorded a lower p99 of 5.434 ms against Bolt’s 6.457 ms.

We stopped this series after one guest to fix terminal device access, input handling and request validation. Those changes produced a new executable. The final analysis keeps binaries separate by SHA-256 even though both reported the same development version. This earlier working tree was never a release or a Git commit.
