# Task `stories-core`: stories and status in the model, store, engine, contract and UI

Telegram stories, WhatsApp status and Instagram stories become one Chirper concept: a **story**
(a short-lived post by a person, viewed in a story strip). This task builds everything except the
three network drivers (each gets its own task afterwards).

**Owned:** `crates/chirper-bridge/src/model.rs`, `crates/chirper-bridge/src/network.rs`,
`crates/chirper-bridge/src/runtime.rs`, `crates/chirper-net-testnet/**`,
`crates/chirper-core/src/{model.rs,store/**,engine/**}` (new files welcome, e.g.
`store/stories.rs`, `engine/stories.rs`), `crates/chirper-core/tests/**`,
`src-tauri/src/commands.rs`, `src-tauri/src/lib.rs` (command registration only),
`src-tauri/capabilities/**` / `src-tauri/permissions/**` (only to allow the new commands),
`docs/CONTRACT.md`, `ui/src/lib/core/**`, `ui/src/screens/inbox/**`, new `ui/src/screens/stories/**`,
`ui/src/lib/components/**` (new components only, do not restyle existing ones).
Read `docs/DESIGN.md` (binding: bold colour banners, colour coding by network, minimal text,
motion tokens) before any UI work.

## Model (chirper-bridge)

- `RemoteStory { id, owner: RemoteUser, posted_ms, expires_ms, content: Content, seen: bool,
  from_me: bool }` (content is media or text; captions in `Content::Media.caption`).
- `Event::Story(RemoteStory)` (new or updated) and `Event::StoryRemoved { owner_id, id }`.
- Mark-seen goes through a new **`Session` trait method with a default body**,
  `async fn view_story(&mut self, owner_id: &str, id: &str) -> Result<()> { Err(Error::Unsupported("stories")) }`,
  not a new `Command` variant: drivers match `Command` exhaustively and you may not edit them.
  Do **not** add a field to `Capabilities` (drivers build it with struct literals, so a new field
  breaks them). Instead add `fn supports_stories(&self) -> bool { false }` to the `Network` trait;
  drivers opt in by overriding it. The wire `capabilities.stories` comes from it.
- Runtime: route both events with the network/login (local ids: derive a story id in the style of
  `ids::event_id_for`, keyed by network + login + owner + story id); call `view_story` only when the
  capability is on.

## Store (schema v7)

Migration 7 adds `story(story_id PK, network, login_id, owner_id, owner_name, owner_avatar,
posted, expires, kind, body, media_path, media_key, mime, width, height, duration_ms, seen,
from_me)` with an index on `(expires)` and `(network, login_id, owner_id)`. Media goes through the
OCV1 vault exactly like message media. Expired stories are purged on open and every 10 minutes
(media files deleted too). Keep v1–v6 untouched; add a migration test from a v6 database.

## Engine and contract

- Commands: `listStories()` → owners grouped, newest first: `[{ network, loginId, owner: { id,
  name, avatarUrl }, stories: [Story], unseen: number }]`; `markStorySeen({ storyId })` → stores
  seen and calls the session's `view_story` when the network supports stories.
- Events: `story` (a Story), `story_removed` ({ storyId }).
- `Story` wire object: `{ storyId, network, loginId, ownerId, postedAt, expiresAt, type, body,
  media, seen, fromMe }` (media like a message's media object, served by `chirper-media://`).
- `capabilities.stories` on the wire network row, from `Network::supports_stories()`.
- Update `docs/CONTRACT.md` (a new "Stories" section) and the UI types.
- Golden test: the Go contract has no stories. Extend `crates/chirper-core/tests/golden.rs` with an
  explicit, documented `ADDITIONS` list of keys that may exist beyond the Go contract
  (`capabilities.stories` on network rows), and keep everything else exact.

## Demo network

`chirper-net-testnet` posts a few demo stories (an image and a text story, one seen, one unseen),
so the UI and tests have data. Also add stories to the browser demo core (`ui/src/lib/core/fake.ts`
and its demo data) with the same shape.

## UI

- A **story strip** at the top of the inbox, shown only when there are stories: one round avatar
  per owner with a ring in the owner's network colour (unseen: full ring, seen: thin muted ring),
  ordered unseen first. No labels beyond the first name.
- A **viewer**: full screen, the network's colour as a thin top banner with segmented progress
  bars, tap right/left for next/previous, swipe down or Escape to close, auto-advance (5 s for
  images/text, the media length for video), marks seen as each story is shown. Respect
  `prefers-reduced-motion`. Keyboard accessible on desktop.
- Component tests for the strip ordering and the viewer navigation.

## Gates

`cargo test -p chirper-bridge -p chirper-net-testnet -p chirper-core`, clippy `-D warnings` and fmt
for those crates and `chirper-app`; `pnpm -C ui check`, `pnpm -C ui test`, `pnpm -C ui build`.
