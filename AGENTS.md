# Keep documentation current

Update documentation as part of every change that affects users or operators. Ship the code, tests and relevant docs together. For internal changes with no visible effect, leave unrelated docs alone.

- Check the README, CLI help, package descriptions and platform guides when setup, supported workloads or defaults change. Flag any GitHub About text that also needs updating.
- Document commands, prerequisites, examples, failure behavior and limitations in the relevant guide. For services, explain what keeps the application running, what stops it and which data survives.
- Update the Docker compatibility matrix when behavior changes. Keep future work in the roadmap. Describe verified support precisely and preserve historical measurements.
- Prefer a single authoritative guide for each topic. Update incoming links when moving content. Run the documentation checks in CONTRIBUTING.md and exercise changed examples on the relevant platform. Report anything unverified.
