# Task `matrix`: Matrix in `crates/chirper-net-matrix`

**Owned:** `crates/chirper-net-matrix/**` (new crate; the lead has added it to the workspace).
Read `README.md` and `_driver-common.md` first. Our own client of the Matrix Client-Server API
(v1.12): no SDK (no `matrix-sdk`, `ruma`, `vodozemac`). Reference (read-only):
`/Volumes/SSD/Code/Chirper/third_party/mautrix-go/` (`client.go`, `sync*.go`, `event/`, `id/`,
`crypto/` for the E2EE flows, `format/` for HTML), and the Matrix specification.

The Go build had no Matrix network, so ids are ours: portal id = room id (`!x:server`), message id =
event id (`$…`), user id = MXID (`@u:server`), login id = MXID with `@`/`:` mapped to a safe token
(document and pin the mapping). Network id `matrix`, name "Matrix", colour from the spectrum rule in
`docs/DESIGN.md` §3.2 (pick the free hue slot; state which).

## Phase 1 (this task): everything except end-to-end encryption

- **Logins:** `password` (homeserver or MXID, user, password; `.well-known` discovery;
  `m.login.password`), `sso` (the homeserver's SSO page in the app webview through a `Cookies`
  step: the redirect to a local `loginToken` URL is caught with `wait_for_url_pattern` and
  `extract_js` returns the token; then `m.login.token`), `token` (an existing access token). Store
  homeserver URL, access token, device id, user id. Refresh tokens if the server issues them.
- **Sync:** `/sync` long-poll (timeout 30 s, a filter limiting timeline and state), `since` saved in
  `ctx.data_dir/state.json` (atomic, 0600); initial sync → `Event::Chat` per joined room (name from
  `m.room.name`, canonical alias, or heroes; DM from `m.direct` account data; avatar from
  `m.room.avatar` via authenticated media `/_matrix/client/v1/media/download`; topic; member
  count; spaces as `is_space` and `parent` from `m.space.parent`/`m.space.child`), invites as chats
  with a notice, leaves as `ChatRemoved`.
- **Timeline → events:** `m.room.message` (text/emote/notice with `formatted_body` sanitised to the
  HTML subset; image/file/audio/video downloaded via authenticated media, max 100 MiB; location),
  replies (`m.in_reply_to`, strip reply fallbacks), edits (`m.replace` → `edit_of`), reactions
  (`m.annotation` aggregated into full sets), redactions, `m.receipt` (read, our own → read
  position), `m.typing`, membership changes, stickers. Encrypted events (`m.room.encrypted`) → one
  `Unsupported` "Encrypted message — end-to-end encryption arrives in the next step".
- **Commands:** send text (with `formatted_body` for HTML), replies, media (upload
  `/_matrix/media/v3/upload`, then the message), edit (`m.new_content`), redact, react/unreact
  (store our reaction event ids to redact them), read receipts (`/receipt/m.read` +
  `m.fully_read`), typing.
- **Backfill:** `/messages?dir=b&from=<prev_batch>`; cursor = the token.
- **Rate limits:** `M_LIMIT_EXCEEDED` with `retry_after_ms`.

## Phase 2 (later, separate message from the lead): E2EE with `chirper-olm`

Design the session so this plugs in without rewriting: device keys and one-time key upload, key
query/claim, to-device events, Olm sessions, Megolm room keys (receive, share on send to encrypted
rooms), device tracking from `device_lists`, SAS verification over to-device, key backup restore.

## Tests

A fake homeserver (local TCP HTTP) serving well-known, login, sync (initial + incremental), messages,
media, send, redact, receipts; end-to-end: password login → connect → chats → a live message →
send → edit → react → backfill. Pin the id mapping, HTML sanitising and reply-fallback stripping.
Gates: `cargo test -p chirper-net-matrix`, clippy `-D warnings`, fmt.
