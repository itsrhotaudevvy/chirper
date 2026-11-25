# Chirper roadmap (from 2026-11-25)

The app ships WhatsApp, Telegram, Discord, Fluxer and SMS today. The product owner added the
items below. Every item is our own code (no client SDKs; see `docs/specs/README.md`), built by
specified implementation agents and reviewed by the lead. Each task has a brief in `docs/specs/`.

## 1. More networks

| network | crate | state | brief |
| --- | --- | --- | --- |
| X (Twitter) | `chirper-net-twitter` | plain DMs nearly done on `wip/more-networks`; XChat after | `twitter.md` |
| Instagram | `chirper-net-meta` (`Instagram`) | lightspeed client in progress on `wip/more-networks` | `meta.md` |
| Matrix | `chirper-net-matrix` + `chirper-olm` | new | `matrix.md`, `olm.md` |

Once a driver is complete it joins the default build. The shipped set then becomes WhatsApp,
Telegram, Discord, Fluxer, SMS, Instagram, X and Matrix; Messenger and the others stay behind
`more-networks`.

## 2. A private, secure on-device protocol (all four layers)

1. **UI ↔ core channel** (`secure-channel.md`). The webview receives only what it renders. It
   never sees tokens, cookies or keys, and never sees raw network payloads. Commands are typed and
   schema-checked, with per-window capabilities. Events are minimised to what the visible screen
   needs.
2. **Storage at rest** (`secure-storage.md`). A key hierarchy: a root key in the OS keystore
   wraps a database key, per-account secret keys and a media key. The search index lives inside
   the encrypted database. Secrets are zeroized in memory. Locking the app drops the unwrapped
   keys from memory, and the user can choose to wipe after failed unlocks.
3. **Device-to-device sync** (`device-sync.md`). A serverless, end-to-end encrypted protocol
   between the user's own devices. Pairing uses a QR code with an X25519 Noise handshake and a
   verification code, over the local network or via an encrypted export file. It replaces the
   password-encrypted JavaScript sync bundle.
4. **Driver isolation** (`driver-isolation.md`). Each driver gets only its capabilities:
   network access limited to its hosts, through the bridge's HTTP/WebSocket layer; its own secret
   namespace; and its own data directory. A panic in one driver cannot take down the others.
   Process isolation on desktop is a later step.

## 3. Stories and status

Stories (Telegram), Status (WhatsApp) and Stories (Instagram), viewed in a story strip
(`stories-core.md` for the model/store/engine/contract/UI, then one driver task each).

## 4. Own accounts, one main

Several accounts on the same network (for example two WhatsApp numbers), each shown under its own
colour banner. One account per network is marked **main**: it is the default for new chats and
its profile is the one shown (`accounts-main.md`).

## Order

- Wave A (independent crates): X, Instagram, `chirper-olm`, Matrix client (unencrypted parts).
- Wave B (core, one at a time): stories core, then own accounts with a main one.
- Wave C: Matrix E2EE integration; story drivers for Telegram, WhatsApp and Instagram.
- Wave D (security, each touching the core in turn): storage at rest, UI ↔ core channel,
  driver isolation, device-to-device sync.
