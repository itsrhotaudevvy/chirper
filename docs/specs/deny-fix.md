# Task `deny-fix`: make the cargo-deny CI step pass

CI run 45577304625 on `main` failed only in "Dependency policy (cargo-deny)". The log, already
stripped of colour codes, is at
`/private/tmp/claude-501/-Volumes-SSD-Code-Chirper/4a8346b8-996b-4e95-99ef-6df6bfc36e5b/scratchpad/deny.log`.

**Owned:** `deny.toml`, `Cargo.lock`, and the version strings of dependencies in any `Cargo.toml`
(only to move a pinned version to a fixed release; no code changes). Install cargo-deny locally
first: `cargo install cargo-deny --locked` (into ~/.cargo/bin), then reproduce with
`cargo deny check` from the repository root.

1. **Licences** (4 rejections): `MIT AND BSD-3-Clause AND blessing AND WTFPL` (find the crate:
   most likely the bundled SQLite/SQLCipher in libsqlite3-sys) and `CDLA-Permissive-2.0` (three
   crates; most likely webpki-roots / webpki-root-certs, the Mozilla CA bundle). All three are
   permissive and compatible with distributing Chirper under AGPL-3.0. Add `blessing`, `WTFPL` and
   `CDLA-Permissive-2.0` to `[licenses].allow` with a comment naming the crates that need each.
   Prefer a narrow `[[licenses.exceptions]]` per crate if that keeps the policy tighter. Choose one
   approach and say why.
2. **Vulnerabilities:**
   - RUSTSEC-2026-0594, `cookie` 0.18.2: `cargo update -p cookie` to >= 0.18.3. If a crate pins it
     exactly, move the pin.
   - RUSTSEC-2026-0592, `url` 2.5.8 (stack overflow in `Url::origin()` on nested `blob:` URLs):
     check for a fixed release (`cargo search url --limit 1`, then `cargo update -p url`). If none
     exists yet, add an ignore entry whose reason states why Chirper is not exposed (grep every
     `.origin()` call on a `url::Url` in crates/ and src-tauri/; list who calls it on untrusted
     input, if anyone) and that the entry should be removed when a fix ships.
3. **Unmaintained** (no safe upgrade): RUSTSEC-2026-0173 proc-macro-error2, RUSTSEC-2026-0441
   pin-utils, RUSTSEC-2026-0543 chrono. For each, find who depends on it (`cargo tree -i <crate>
   -e normal,build --target all`). If only third-party crates (Tauri, GTK bindings, …) pull it in,
   add an ignore entry in the style of the existing ones in deny.toml (`{ id, reason }` naming the
   dependency chain, "no safe upgrade yet"). If one of our own crates depends on it directly,
   report it instead of rewriting code.

Done means `cargo deny check` passes locally, and `cargo test --workspace` and
`cargo clippy --workspace --all-targets -- -D warnings` still pass after the lockfile changes.
Workspace-wide commands are allowed for this task (no other agent is editing at the same time). In
every shell command first run
`export PATH=$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:$PATH CARGO_TARGET_DIR=/Volumes/SSD/Code/Chirper-rust/target/agents/deny`.
Never touch git. End with the final report from `docs/specs/README.md`.
