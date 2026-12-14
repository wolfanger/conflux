# Rusty Teams for GNOME

A GTK 4 + libadwaita frontend for Rusty Teams. It reuses the backend crates of this workspace
(`session`, `browser`, `graph`, `chatsvc`, `store`, `teams-core`) and replaces only the GPUI UI.
The GPUI app in `crates/app` is untouched, so upstream changes merge cleanly.

<img src="data/screenshot.png" alt="Rusty Teams for GNOME with demo data" width="900">

## Run

```sh
cargo run -p teams-gnome -- --demo     # made-up data, no account, nothing is sent
cargo run -p teams-gnome               # your Teams account
crates/gnome/install.sh                # release build into ~/.local, with menu entry and icon
crates/gnome/install.sh --uninstall
```

The workspace links with `mold`. Without it, build with `RUSTFLAGS="-C link-arg=-fuse-ld=lld"`
(`install.sh` does this for you).

Sign-in works like the GPUI app on Linux: a Chromium- or Firefox-based browser runs headless with
its own profile and shows a window only when Microsoft asks you to sign in. The GNOME app uses
its own account name (`gnome`), so its cache and browser profile are separate from the GPUI app's
and both can be installed side by side. `--account work` gives a second, separate account.

## What works

- Chat list with unread, muted and meeting chats, previews and times; search
- Teams and channels, collapsible, unread channels in bold
- Messages: day separators, sender grouping, own messages on the right, rich text (bold, italics,
  links, lists, code, quotes, tables as text), reactions, edited and importance labels, file names
- Channel posts as cards with their replies, Reply and new posts
- Sending (Markdown, like the GPUI composer), drafts per conversation, failed sends come back
- Live updates over the Teams realtime socket, read state synced to Teams
- Desktop notifications for chats and channel @mentions; clicking one opens the conversation
- Runs in the background after the window is closed; start on login (Preferences)
- Adaptive layout down to 360 px, light and dark style, system accent color

Not yet: calls and meetings, calendar, activity feed, adding reactions, editing and deleting,
images and file downloads, @mention picker, message search, presence, guest orgs, personal Teams
accounts, Flatpak. Per `GUARDRAILS.md` there are no buttons for these until they work.

## How it is built

```
GTK main loop                               tokio runtime (src/runtime.rs)
───────────────────────────────────────     ─────────────────────────────────────────
ui/window.rs  ui/sidebar.rs                 backend/live.rs   session → SyncEngine,
ui/conversation.rs  ui/composer.rs            realtime loop, refresh loop, commands
    │  reads the cache directly (Store)     backend/browser_host.rs  sign-in browser
    │  sends Command ────────────────────►  backend/demo.rs   seeded temp cache
    ◄──────────────── Event (async-channel)
```

- The UI reads from `Store` synchronously (fast SQLite reads) and sends everything that touches
  the network as a `backend::Command`. Changes come back as `backend::Event`s.
- `backend/browser_host.rs` is a trimmed port of `crates/app/src/linux_browser.rs` and
  `backend/live.rs` follows `crates/app-state/src/backend.rs`. Those upstream files carry
  GPUI types, so they cannot be shared as they are. When upstream changes its sign-in or sync
  supervisor, port the change here too.
- Lists use `GtkListBox` over a `gio::ListStore`; `ui::splice_diff` replaces only the changed
  middle of a list, so a new message does not rebuild the rest.
- Preferences live in `~/.config/rusty-teams-gnome/settings.json` (no GSettings schema to
  install for `cargo run`). They are app-only settings, never stored in the Teams account.

## Keeping up with upstream

```sh
git fetch upstream
git rebase upstream/main      # or merge; this branch only adds crates/gnome
cargo test -p teams-gnome
```

The application id `io.github.rustyteams.Gnome` is a placeholder. Change it to
`io.github.<your GitHub user>.RustyTeams` before publishing: `APP_ID` in `src/main.rs`, the file
names in `data/`, and `install.sh`.
