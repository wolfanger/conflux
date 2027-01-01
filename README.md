<div align="center">

<img src="crates/gnome/data/icons/hicolor/scalable/apps/io.github.wolfanger.Conflux.svg" alt="" width="96">

# Conflux

**An unofficial Microsoft Teams client for GNOME, written in Rust with GTK 4 and libadwaita.**

*Many voices. One workspace.*

<img src="crates/gnome/data/screenshots/chat.png" alt="A group chat in Conflux with a pinned message, a picture, reactions and the formatting bar open" width="900">

</div>

> [!NOTE]
> Conflux is an independent community project and is not affiliated with, endorsed by, or
> sponsored by Microsoft. Microsoft Teams is a trademark of the Microsoft group of companies.
> It uses the same web APIs as the Teams web app, which can change at any time.

## Run

```sh
cargo run -p conflux -- --demo    # made-up data, no account needed
cargo run -p conflux              # your Teams account
crates/gnome/install.sh           # install to ~/.local with a menu entry
```

Ready-made packages:

- **Arch Linux** (AUR): `conflux-teams` builds from source, `conflux-teams-bin` installs the
  ready-made program.
- **Ubuntu 26.04 LTS and 26.10**: download the `.deb` from the
  [latest release](https://github.com/wolfanger/conflux/releases/latest), then run
  `sudo apt install ./conflux-teams_*.deb`.
- **Other distributions**: the `.tar.zst` there holds the program for GTK 4.18, libadwaita 1.7 and
  glibc 2.43 or newer. Voice messages and videos need GStreamer's base and good plugins and its libav
  plugin (`gst-plugins-base`, `gst-plugins-good`, `gst-libav`).

The ready-made ones have no hardware video for NVIDIA cards in calls; those use the processor.
Build `conflux-teams` with `cuda` installed to get it.

The app is in [`crates/gnome`](crates/gnome); its README lists what works, how it is built and
how sign-in works. [Building](#building) lists what to install first.

## Screenshots

All screenshots show the made-up `--demo` data.

<table>
  <tr>
    <td align="center"><img src="crates/gnome/data/screenshots/chat-dark.png" alt="A chat in the dark style with a quoted reply and reactions" width="420"><br>Replies, reactions and the dark style</td>
    <td align="center"><img src="crates/gnome/data/screenshots/call.png" alt="A meeting with six people, live captions, a raised hand and a reaction" width="420"><br>Meetings with captions, raised hands and reactions</td>
  </tr>
  <tr>
    <td align="center"><img src="crates/gnome/data/screenshots/calendar.png" alt="The calendar's work week with today's meetings and a Join button" width="420"><br>The calendar, with Join for the next meeting</td>
    <td align="center"><img src="crates/gnome/data/screenshots/channel.png" alt="A team channel with an important post and threaded replies" width="420"><br>Team channels with posts and replies</td>
  </tr>
  <tr>
    <td align="center"><img src="crates/gnome/data/screenshots/threads.png" alt="A channel laid out as threads, with one thread and its two replies open beside the messages" width="420"><br>Threads beside the conversation</td>
    <td align="center"><img src="crates/gnome/data/screenshots/usage/manage-team.png" alt="Manage Team with a pending join request and the members with their roles" width="420"><br>Teams, members and channels managed in the app</td>
  </tr>
</table>

## Using Conflux

A short tour for your first day. The pictures show the `--demo` data, so you can try all of this
without an account. With a personal Microsoft account (the free Teams), Conflux has chats only:
no **Activity**, **Teams** or **Calendar**, no **New Chat**, no changing of a chat's people or
name or of your picture, no pinned chats, no saved or pinned messages, no files to attach,
pictures to paste or GIFs to send, no calls and no status.

### Signing in

At the first start, Conflux asks for your email address to tell a work or school account from a
personal one. Choose **Continue**, then sign in on Microsoft's page in the browser window that
opens. To use another account later, click your picture at the top left and choose
**Switch Account…**. Conflux asks first, then removes the old account's chats, sign-in and unsent
drafts from this computer; nothing on Teams is deleted.

<img src="crates/gnome/data/screenshots/usage/sign-in.png" alt="The Switch Account page with an email address typed in and the Continue button; the first start shows the same page as Sign In to Teams" width="380">

### Chats

The buttons above the list switch between **Activity**, **Chat**, **Teams** and **Calendar**; the
pencil next to the menu is **New Chat**. Beside the message box are **Format** for bold text and
lists, **Attach** for files, and **Emoji**. Point at a message to react to it, or open its
**More Options** (⋮) to reply, forward or copy, and to edit or delete your own. **Reply** on
further messages puts up to five of them into one answer.

To send a screenshot or a copied picture, paste it into the message box with Ctrl+V. Files copied
in GNOME Files are attached the same way. **GIF** beside the message box has moving pictures
and Teams' stickers to send; memes take your own text. Click a video file or a clip in a message to play it in
Conflux.

<img src="crates/gnome/data/screenshots/usage/stickers.png" alt="The Stickers tab beside GIFs with a search, the category Designers and its stickers, which are plain smiling faces in the demo" width="760">

**Save This Message** in a message's menu keeps it for you alone; **Saved Messages** in the main
menu (☰) lists them. **Pin for Everyone** shows a message in a bar above the conversation, for
everybody in it.

Right-click a chat in the list to change it for yourself: **Pin Chat** keeps it at the top, **Mark
as Unread** reminds you to come back to it, **Mute Chat** stops its notifications, and **Hide
Chat** takes it off the list until somebody writes there. Nobody else sees these, and the other
Teams apps follow them.

With the keyboard, press Shift+Tab in the message box until a message has a frame, and Up or Down
for the others. Menu or Shift+F10 then opens the same menu, and Tab goes on to the message's text
and buttons.

<img src="crates/gnome/data/screenshots/usage/message-actions.png" alt="A chat with the reaction bar over one of your own messages and its menu open: Reply, Forward, Copy Text, Save This Message, Pin for Everyone, Edit, Delete and Remind Me" width="760">

The people symbol with a number, at the top right of a group chat, shows who is in it. **Add
People…** there asks how much of the chat they may read: nothing from before, the last days or
all of it. The × beside someone removes them, once the chat has three people or more, and **Leave
Chat…** takes you out. **Name Group Chat…** and **Change Picture…** change it for everyone, and
everyone in the chat sees a line about such changes. In a chat of two, **Add People** starts a new
group chat, and the two of you keep yours.

<img src="crates/gnome/data/screenshots/usage/chat-people.png" alt="A group chat with its people open: four participants, a button to remove each of the others, and Add People, Name Group Chat, Change Picture and Leave Chat" width="760">

### Teams and channels

Choose **Teams** above the list and then a channel. Write a new post in **Start a post**, or
answer one with **Reply** below it. **Shared Files and Links**, the page symbol at the top right,
opens the channel's files: **In Library** has its folders and documents, **In Messages** what was
shared in posts. Word, Excel and PowerPoint files open in your browser; **Download** in a file's
menu (⋮) saves a copy.

<img src="crates/gnome/data/screenshots/usage/channel-files.png" alt="A channel's files with two folders and three Office documents, and one document's menu open: Open in Browser, Download, Copy Link, Version History, Rename and Delete" width="760">

Some channels and chats have threads: "2 replies" under a message opens them beside the
conversation, and **Reply in Thread** in a message's menu starts one. The bell at the top of a
channel's thread follows it. In a chat, **Send to** below the box also puts your reply into the chat.

**Join Team…** and **Create Team…** are below the list. The menu (⋮) at the end of a team or
channel, which a right click opens too, has what you may do with it, such as **Add Channel…**,
**Edit Channel…** or **Leave Team…**. **Manage Team** there has the members and who asked to join,
the channels with the deleted ones, the tags, and for owners the join code and permissions.

**Channel Notifications** in a channel's menu sets what you hear of it: **Banner and Activity** for
every new post, **Activity Only**, or **Off**. Your other Teams apps follow. Mentions of you always
arrive.

### Calls and meetings

What rings, and what does not:

- In a chat with one person, the phone (**Audio Call**) and the camera (**Video Call**) ring them.
- In a group chat, the phone rings everyone. **Meet Now** starts a call that rings nobody; the
  others see it in the chat and can join.
- **Join** takes you into a meeting or a running call, and **Rejoin** back into one that dropped.
  Neither rings anyone.

If you only have a meeting ID, choose **Join With a Meeting ID…** in the main menu (☰). Before a
meeting you can pick camera, microphone and speaker. The bar at the bottom of the call then has
these again, and **Share** for your screen or a window, **Raise Your Hand** and **React**.
**More** (⋮), next to **Leave**, has **Turn On Live Captions**.

<img src="crates/gnome/data/screenshots/usage/call-controls.png" alt="A meeting with six people; above the row of call buttons the More menu is open with Breakout Rooms, Record and Transcribe, Live Captions, Spoken Language, Show Transcript, Whiteboard and Timer" width="760">

### Calendar

**Calendar** shows your meetings by **Day**, **Work Week**, **Week** or **Month**, with the coming
days in a list on the left. **Join** appears there five minutes before a meeting starts. Click a
meeting for its details and to answer with **Accept**, **Tentative** or **Decline**. **Propose New
Time…** sends the organizer your answer with a time that suits you better. For your own,
choose **New Meeting**, give it a title, people and a time, then **Send** (or **Save**, if you
invite nobody); the Teams link is added for you.

To change a meeting you organize, open it and choose **Edit**. **Send Update** then tells everyone
invited. Of a series, only the meeting you opened changes.

<img src="crates/gnome/data/screenshots/usage/new-meeting.png" alt="The New Meeting dialog with a title, one invited person, date, start, end, repeat and the Send button" width="380">

### Status

Click your picture at the top left to choose what others see, from **Available** to **Appear
offline**. **Duration** limits your choice to a time, and **Reset Status** undoes it.
**Set Status Message…** adds a short text, and **Schedule Out of Office…** turns on automatic
replies, for a set period if you like. **Change Picture…** changes your picture for everyone in your
organization, if it allows that.

<img src="crates/gnome/data/screenshots/usage/account-menu.png" alt="The account menu with the organizations, the six status choices, Duration, Reset Status, Set Status Message, Schedule Out of Office, Change Picture and Switch Account" width="280">

### Preferences and running in the background

**Preferences** is in the main menu (☰). With **Run in Background** on, closing the window leaves
Conflux running, so messages and calls still reach you: start it again to bring the window back,
or choose **Quit** in the main menu to end it. **Desktop Notifications** switches the ones for
messages; calls always ring. The **Devices** page has your speaker, microphone and camera, and
**Make a Test Call** to try them.

<img src="crates/gnome/data/screenshots/usage/preferences.png" alt="The General page of Preferences with Start on Login, Run in Background, Desktop Notifications, Read Receipts, Channel Posts and Schedule Out of Office" width="460">

### Languages

Conflux is available in English, French, German, Italian and Spanish. It follows the language of
GNOME: **Settings › System › Region & Language**. If a translation is wrong or sounds odd, please
[open an issue](https://github.com/wolfanger/conflux/issues) with the text and what it should say.

### Keyboard shortcuts

**Keyboard Shortcuts** in the main menu (Ctrl+?) lists them all. The main ones:

| Everywhere | | In a chat or channel | | In a call | |
|---|---|---|---|---|---|
| Search | Ctrl+F | Send | Enter, or Ctrl+Enter with formatting shown | Mute or unmute | Ctrl+Shift+M |
| New chat | Ctrl+N | New line | Shift+Enter | Talk while muted | hold Ctrl+Space |
| Mark all as read | Shift+Escape | Show formatting | Ctrl+Shift+X | Camera on or off | Ctrl+Shift+O |
| Preferences | Ctrl+, | Cancel a reply or edit | Escape | Share your screen | Ctrl+Shift+E |
| Close the window | Ctrl+W | Audio call | Alt+Shift+A | Raise or lower your hand | Ctrl+Shift+K |
| Quit | Ctrl+Q | Video call or Meet Now | Alt+Shift+V | Live captions | Alt+Shift+C |
| Accept a call | Ctrl+Shift+S | Shared files and links | Alt+Shift+S | Leave or hang up | Ctrl+Shift+H |
| Decline a call | Ctrl+Shift+D | Message menu | Menu or Shift+F10 | | |

## Building

You need GTK 4.18+, libadwaita 1.7+, Rust 1.96+, clang 21+ and the mold linker.

**1. Install the packages** (each line was tested in a clean container on 2026-12-17):

```sh
# Debian 13 (its default clang is too old, so also: export CXX=clang++-22 in ~/.profile)
sudo apt install build-essential pkg-config curl clang clang-22 mold libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libasound2-dev

# Ubuntu 26.04 / 26.10
sudo apt install build-essential pkg-config curl clang mold libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libasound2-dev

# Fedora 45
sudo dnf install clang mold pkgconf-pkg-config gtk4-devel libadwaita-devel gstreamer1-devel alsa-lib-devel

# Arch Linux
sudo pacman -S --needed base-devel clang mold gtk4 libadwaita gstreamer alsa-lib

# openSUSE Tumbleweed
sudo zypper install clang mold gcc-c++ pkgconf-pkg-config gtk4-devel libadwaita-devel gstreamer-devel alsa-devel
```

**2. Install Rust** with [rustup](https://rustup.rs) (Debian 13 and Ubuntu 26.04 ship one that is
too old; elsewhere the distribution's `cargo` works too):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

**3. Build and run** as shown in [Run](#run). The first build downloads WebRTC (about 160 MB).
`install.sh` checks your GTK and libadwaita first, and uses lld when mold is missing.

**Good to know**

- **Sign-in** needs a browser: Chrome, Chromium, Edge, Brave or Vivaldi, else Firefox. `--demo`
  needs none.
- **Voice messages and videos** need GStreamer's base and good plugins and its libav plugin:
  `gstreamer1.0-plugins-base`, `gstreamer1.0-plugins-good` and `gstreamer1.0-libav` on Debian and
  Ubuntu, `gst-plugins-base`, `gst-plugins-good` and `gst-libav` on Arch Linux. On Debian 13, videos
  also need `libgtk-4-media-gstreamer`, which normally comes with GTK.
- **Tray icon** on GNOME needs the AppIndicator extension (`gnome-shell-extension-appindicator`;
  on by default in Ubuntu). Conflux works without it.
- **Faster video in calls** (optional): install `libva-dev` / `libva-devel` for Intel and AMD, or
  the CUDA toolkit for NVIDIA, before the first build. If you add them later, run
  `cargo clean -p webrtc-sys`. Such a build still runs on computers without that hardware. For a
  package, install both and build with `LK_REQUIRE_HW_VIDEO=1`: the build then stops if one is
  missing, instead of leaving that hardware out.
- **Too old:** Debian 12 and Ubuntu 24.04 LTS have older GTK and libadwaita. Use a newer release.

## Credits

The Teams backend (sign-in, sync, cache, chat services, calling) comes from
[Rusty Teams](https://github.com/danieldaeschle/rusty-teams) by Daniel Däschle and contributors,
MIT licensed (see `LICENSE`). This repository keeps its history and its crates, including the
GPUI app in `crates/app`, so backend fixes can be merged from there:

```sh
git fetch --no-tags upstream && git merge upstream/main
```

## License

Conflux is released under the MIT license, © 2026 wolfanger and Conflux contributors. It is based
on Rusty Teams, MIT licensed, © 2026 Daniel Däschle. See [`LICENSE`](LICENSE) and
[`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) for the vendored crates, dependencies and
libraries it uses and their licenses. Microsoft's default call background pictures are
downloaded from Microsoft at run time when you open the background picker; they are Microsoft's
and not part of Conflux.
