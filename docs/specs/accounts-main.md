# Task `accounts-main`: several own accounts per network, one main

Users can be logged in with more than one account on the same network (for example two WhatsApp
numbers). One account per network is the **main** one: it is the default wherever Chirper must
pick an account of that network, and its profile represents the user on that network.

**Owned:** `crates/chirper-core/src/{model.rs,store/**,engine/**}`, `crates/chirper-core/tests/**`,
`src-tauri/src/commands.rs`, `src-tauri/src/lib.rs` (registration only),
`src-tauri/capabilities/**`, `docs/CONTRACT.md`, `ui/src/lib/core/**`,
`ui/src/screens/settings/**`, `ui/src/screens/login/**`, `ui/src/screens/inbox/**` (only what is
listed below). Read `docs/DESIGN.md` first.

1. **Check what already works.** Log the same network in twice in a test (the demo network and a
   fake host driver): both accounts run, their chats are kept apart (portal receiver / login id),
   logout of one leaves the other. Fix anything that breaks.
2. **Store:** migration 8 (7 is taken by stories) adds `main INTEGER NOT NULL DEFAULT 0` to
   `login`. Exactly one main per network when the network has accounts: the first account of a
   network becomes main; logging out the main promotes the oldest remaining account.
3. **Contract:** `Account.main: bool`; command `setMainAccount({ network, loginId })`; the
   `account` event carries the new flag. Extend the golden test's `ADDITIONS` list (created by the
   stories task; add it if missing) with `main` on accounts.
4. **Defaults:** anywhere the UI picks an account of a network (starting a new chat, the
   compose target when a network has several accounts, the profile shown per network in
   settings), use the main account. Expose `mainAccount(network)` in the UI store.
5. **UI:**
   - Settings → Accounts: accounts grouped by network under the network's colour banner; the main
     one first with a small "Main" mark; a "Make main" action on the others; "Add another
     account" per network.
   - Inbox: when a network has several accounts, the chat row's colour coding stays the network's
     colour and a secondary account is indicated minimally (a small initial or dot of the
     account), per DESIGN.md (no extra rows or labels).
   - Login: adding a second account of a network works and does not replace the first.
6. **Tests:** Rust tests for main assignment, promotion on logout, `setMainAccount`, two accounts
   of one network side by side; UI tests for the grouping and the "Make main" action.

Gates: `cargo test -p chirper-core`, clippy `-D warnings` and fmt for chirper-core and chirper-app;
`pnpm -C ui check`, `pnpm -C ui test`, `pnpm -C ui build`.
