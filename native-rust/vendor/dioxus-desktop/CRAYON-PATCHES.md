# Local desktop policy and window-state fixes

This directory is copied from the published `dioxus-desktop` 0.7.10 crate,
whose crates.io checksum is
`236deb81f1a04de704fb80cf7838c65607441c76914de2e036709540c540a39d`.
The upstream repository is <https://github.com/DioxusLabs/dioxus>.

The packaged `.cargo_vcs_info.json` names commit
`57d6794ad60b949e5bd8aa282f6f8c3dc97a365e` and records `dirty: true`.
The published crate, rather than that Git commit, is the authority for the
copied source. `LICENSE-MIT` and `LICENSE-APACHE`, omitted from the crate
archive, are copied from that exact upstream commit.

Only these upstream files are changed:

- `src/config.rs`: final WebView builder and fallible native initialization
  hooks, each called once per window. Existing APIs retain their behavior.
- `src/webview.rs`: invoke the builder hook after framework defaults and
  invoke the native hook before providing the desktop context. An error
  stops initialization; a partially installed policy is never accepted.
- `src/app.rs`: read and write development window state only when the launcher
  supplies `DIOXUS_SESSION_CACHE_DIR`; never share the global TEMP fallback
  between applications or test fixtures. Restore a position only when the
  effective window rectangle intersects a connected monitor. Preserve valid
  negative coordinates and partially visible windows, and use wide arithmetic
  for coordinate/size limits. An invalid saved position leaves the native
  window manager's placement intact; explicit application positions retain
  precedence.
- `build.rs`: use the published `src/js/native_eval.js` binding directly;
  never invoke Bun or mutate this crate's manifest/assets during a build.
- `Cargo.toml`: remove the now-unused `lazy-js-bundle` build dependency.
  `Cargo.toml.orig` remains the upstream source manifest for reference.

The complete original package, including its generated JavaScript and
TypeScript source, remains present. Binding SHA-256 values are checked by
the application contract tests. If the TypeScript ever changes, regenerate
and review the binding explicitly; ordinary application builds must stay
independent of JavaScript build tools.

| Preserved binding | SHA-256 |
| --- | --- |
| `src/js/native_eval.js` | `fc39bfae6f037e44dafa80b9e8ec022dd9f76f7a515dd455a30afb3d5966ca85` |
| `src/ts/native_eval.ts` | `12780a5b3bdc0ad30dbe4ff5b39f3a5a4d60ee7ef8727ad3d8efcf6782c5e0f7` |

The window-state patch changes only `src/app.rs`; its published and local
source SHA-256 values are:

| Source | SHA-256 |
| --- | --- |
| Published `src/app.rs` | `429e9e6a1db4c5570b914e0e3ff4406b40bef9f8e2015ee51a3ed903bb7f3633` |
| Patched `src/app.rs` | `35c470ba498b9439c1140bd6a720a52373920e7ba9bdf435bcbb66e507df6c83` |

The pure window-state regression tests cover session isolation, negative
secondary-monitor coordinates, multiple displays and their gaps, partial
visibility, fully off-screen/minimized positions, empty rectangles, touching
edges, and integer limits. Run from the application crate:

```sh
cargo test --locked -p dioxus-desktop --lib
cargo clippy --locked -p dioxus-desktop --lib -- -D warnings
```
