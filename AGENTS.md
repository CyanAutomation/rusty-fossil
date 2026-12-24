# Rusty Fossil agent guidance

## JavaScript and TypeScript quality

- The repository-root npm package is development-only. Install locked tooling with `npm ci --ignore-scripts`; do not alter the runtime packages under `worker/pi` or `docs-ui` simply to run Fallow.
- Fallow covers the JavaScript/TypeScript docs renderer, Pi worker and mock provider, related tests, deployment checks, and JavaScript tooling. The generated `crates/rusty-fossil/static/docs.js` is excluded because its TypeScript source is analyzed. Rust code remains covered by the existing Cargo and CI checks.
- Stage intended JS/TS changes and run `npm run fallow:staged` before committing. Review and fix or explain introduced findings, preserving behavior and tests.
- Before completing a PR, fetch the actual target branch and audit the entire branch: `test -n "${TARGET_BRANCH:-}" && git fetch --no-tags origin "refs/heads/$TARGET_BRANCH" && base="$(git merge-base HEAD FETCH_HEAD)" && npm run fallow:audit -- --base "$base" --gate new-only`. Report the actual verdict. A missing/failed audit is unverified, not a pass.
- Existing findings remain advisory; do not broaden exclusions or weaken tests to clear a report. Keep the existing Rust, Pi runtime, deployment and security checks.
