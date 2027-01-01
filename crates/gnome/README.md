# Conflux (crate `conflux`)

The GTK 4 + libadwaita app. It reuses the Teams backend crates of this workspace
(`session`, `browser`, `graph`, `chatsvc`, `store`, `teams-core`, `calling`), which come from
Rusty Teams.
The Rusty Teams GPUI app in `crates/app` is left as it is, so upstream changes merge cleanly.

<img src="data/screenshots/chat.png" alt="A group chat in Conflux with a pinned message, a picture, reactions and the formatting bar open" width="900">

<img src="data/screenshots/call.png" alt="A demo meeting with live captions, a raised hand and a reaction" width="440"> <img src="data/screenshots/files.png" alt="The files library of a demo team channel" width="440">

More in the [main README](../../README.md#screenshots); all of them show `--demo` data.

## Run

```sh
cargo run -p conflux -- --demo     # made-up data, no account, nothing is sent
cargo run -p conflux -- --demo-personal   # the demo as a personal Microsoft account
cargo run -p conflux            # your Teams account
crates/gnome/install.sh                # release build into ~/.local, with menu entry and icon
crates/gnome/install.sh --uninstall
```

What to install first (per distribution, with the oldest GTK, libadwaita, Rust and clang), the
optional extras and what the app needs at run time are in the root README's
[Building](../../README.md#building) section. The workspace links with `mold`; without it, build
with `RUSTFLAGS="-C link-arg=-fuse-ld=lld"` (`install.sh` does this for you).

Sign-in works like Rusty Teams on Linux: a Chromium- or Firefox-based browser runs headless with
its own profile (`conflux-chrome` or `-firefox`) and shows a window only when Microsoft
asks you to sign in. The cache is in `~/.local/share/conflux`, preferences in
`~/.config/conflux`, so nothing is shared with an installed Rusty Teams.
`--account work` opens a second account with a folder and a sign-in of its own (`conflux-work`).
Only one account runs at a time: every start uses the same application ID, so while Conflux runs,
also in the background, another start only brings its window to the front, whatever `--account`
says. Quit Conflux first (Ctrl+Q).

Personal Microsoft accounts (Teams Free on `teams.live.com`) work as in Rusty Teams (ADR 0031):
each account folder is either work or personal, kept in `account-context.json` there. The first
start of a new folder asks for your email and Microsoft's user realm tells the two apart (no
answer means work); a folder that ran before (its cache, `orgs.json` or its sign-in profile)
stays work without asking. `--personal` makes the folder personal, as in Rusty Teams. When work
Teams refuses the account that signed in (a personal one), the app goes over to the personal path,
as Rusty Teams' relaunch does; the folder keeps it only once the personal sign-in has worked.
Switch Account in the account menu (Rusty Teams' "Switch account") asks for the email of the
account to open; closing the page changes nothing. The email of the account that is signed in
(its address or sign-in name, in any case) keeps everything, also when it is the folder's other
kind of account; opening that one asks first when there are unsent drafts, which a restart loses.
For an email Microsoft does not know (a personal account can have its own domain) the app asks
whether it is a work or a personal account. Another email asks first, naming both accounts, and
then removes the old one from this computer: its caches (`cache.sqlite3`,
`cache-<tenant>.sqlite3`, `orgs.json`), `images`, `opened-pictures` and its sign-in browser
profiles; for a personal account the `-personal` ones.
Call settings, preferences, downloads and the other kind of account stay, and nothing on Teams is
deleted. The app restarts for it: `switch_account.rs` removes everything at the start, before a
cache or browser opens, and goes on with it after a crash. It removes only the account named in the
question, and a switch that failed is over: nothing goes later without a new yes, and what could
not go back at once does at the next start. The account's notifications are withdrawn first, also
those of earlier runs; one of a chat or meeting that the cache no longer has can stay. The demo
shows it and deletes nothing.

The account's folder and its account files are for your user only (modes 0700 and 0600).

A personal account has its own browser profile (`conflux-chrome-personal`), cache
(`cache-personal.sqlite3`) and pictures (`images-personal`). To keep a work and a personal account
both signed in, give one of them its own folder, e.g. `conflux --account home --personal`, and
quit Conflux to change between them.

## What works

- Chat list with unread, muted and meeting chats, previews and times; search. Mark All as Read
  in the main menu (Shift+Escape), as Rusty Teams' chat list menu: on Chat every unread chat
  (muted ones too), on Teams every channel, through Teams' own "mark all channels read"
- Pinned chats (work accounts): Pin Chat and Unpin Chat in a chat's menu (right click, long press,
  Menu or Shift+F10) put it under "Pinned" on top of the list. It is Teams' Favorites folder, so
  Teams' other apps show the same chats in the same order; a pin made there arrives with the next
  read of the folders (up to ten minutes while live updates work). As in Teams, pinning a chat
  takes it out of a section of your own. Pinned channels and your own sections are not shown here
- Also in a chat's menu, as in Rusty Teams: Mark as Read or Unread (the open chat stays unread until
  you click it again or write), Mute or Unmute Chat, and Hide Chat with Undo. A hidden chat comes
  back when somebody writes there. They are saved to the Teams account, and nobody else sees them
- Activity, as Teams' feed: mentions, replies, reactions, missed calls and more, new ones in
  bold with a count on the tab; opening one shows the message and marks it read; Mark All as Read
- Search (Ctrl+F): chats and channels by name, and the messages holding every word typed
  (in the cache, best match first; `from:name` for a sender). A found message opens marked
- Teams and channels, collapsible, unread channels in bold. Teams and channels you hid in Teams are
  not listed; show them again in Teams itself
- Messages: day separators, sender grouping, own messages on the right, rich text (bold, italics,
  links, lists, code, quotes, tables as text), reactions, edited and importance labels
- Forwarded messages, as in Rusty Teams: "Forwarded" over the forwarder's comment, and the original
  in a quote frame with its sender, time and text. A forward cached before its original was kept
  says "Loading forwarded message" until the first sync after start reads it again, or "Original
  message not available" when Teams no longer has it. Copy Text takes the original too
- Pictures in messages (click opens the image viewer) and file cards: a click downloads into
  Downloads with progress, the next click shows it in its folder; Open in browser and Copy link.
  Loop components open in the browser. Picture files (PNG, JPEG, GIF, WebP and the other image
  kinds), here, in the Shared dialog and in a channel's library, open in the image viewer, as
  in Rusty Teams: a click fetches the file into `opened-pictures` in the account's folder (kept
  for a week) rather than Downloads, which their menu's Download still offers. Office documents (Word, Excel, PowerPoint, OneNote, Visio)
  open in Office for the web, here and in the Shared dialog and a channel's library: a click
  and Open in Browser open them there (Teams opens them in its own Office viewer, which Conflux
  does not have), Download is in their menu. A file link on SharePoint or OneDrive for work or
  school gets SharePoint's `web=1`, as its plain link may just download the file; the library's
  `Doc.aspx` link and sharing links open as they are, and Copy Link copies the plain link.
  Personal accounts' files keep their link. A Teams message link (teams.microsoft.com,
  teams.cloud.microsoft or msteams:) opens that chat or channel here at the message, marked, as
  in Rusty Teams; a message older than the cache is fetched (a channel post with its replies, a
  chat's older pages) for up to a minute, then "Could not find the message". A link to a
  conversation the account does not list opens in the browser. Links from Teams data (messages, files, recordings, a
  call's whiteboard) open only as Rusty Teams' `openable_url` allows (web, mail, phone, Teams,
  Office documents on https); others, such as files or shares, are refused with a toast
- Shared files and links of a chat or channel (header button, Alt+Shift+S): All, Files and Links,
  in "This week" and "Earlier", downloading like the cards. Its search (the header's search
  button, Ctrl+F, or just typing in the dialog) narrows the list as you type, together with
  All, Files and Links: by the file's name, the link's address and preview title, who shared it,
  the post and the message's whole text, without regard to case or accents (Latin, Greek and
  Cyrillic; other scripts' marks count), every word typed. Down moves from the search into the
  list; typing there goes on in the search. Escape closes and clears the search, also from the
  list; the next Escape closes the dialog. Microsoft's support page "Search for messages and
  more in Microsoft Teams" says the Shared tab can be searched; the message center announced
  its keyword search as coming (MC800850, MC1025217), and its texts are not known here, so
  Conflux's are its own. What is searched is what the dialog lists: the newest 5000 messages
  in the cache. Older messages Conflux has not loaded yet (scroll back in the conversation to
  load them) are neither listed nor searched
- A channel's files, its SharePoint library (Teams' Files tab), in the same dialog: "In Library"
  (the default) next to "In Messages". Folders first, then files, with when, by whom and the size
  or item count; a folder opens as a page of its own with a back button. A file downloads like a
  card; the row menu has Open in Browser, Download and Copy Link. Each folder has New Folder…,
  Upload… (several files, with a progress bar) and Open in Browser, and the same search over
  its own list, by name and who changed it last. Subfolders and what is inside files are not
  searched: that is SharePoint's search (Graph's drive search), which the backend crates do not
  offer yet. On the first page, the search also narrows "In Messages"
- In a channel's library, the menu of a file or folder you may change: Rename…, Delete… (to the
  recycle bin) and, for a file, Version History… with Restore for the older versions
- Channel posts as cards with their replies, Reply and new posts. As in Rusty Teams, the Posts
  feed is ordered by each post's newest activity (a reply moves its post), each time naming its
  day ("Yesterday 09:20", "Mon 14:05"); Preferences › General › Channel Posts picks Newest
  Activity First (Teams' default: newest on top, the box to start a post above them) or Oldest
  First (newest at the bottom, the box below)
- Reply quotes a message, and up to five of them in one message: Reply on another one adds it, its
  × takes it away and Escape drops them all. In a channel the quotes are of one post's thread
- Teams and channels, from the menu at the end of a row (or a right click on it), each entry only
  for those Teams lets use it: Add, Edit, Leave and Delete Channel, a channel's layout as posts or
  threads, Edit Team with its privacy, Change Picture, Archive, Restore, Leave and Delete Team.
  Create Team and Join Team (by name or with a code) are below the list. Manage Team shows who
  asked to join, members with their role, the channels with the deleted ones to restore, tags with
  their people, and for owners the join code and what members and guests may do. An archived team
  or a moderated channel says why you cannot write there
- Threads, in channels laid out as threads and in chats Teams gave threads: "2 replies" under a
  message opens them beside the conversation (over it in a narrow window), Reply in Thread starts
  one, "New" marks replies you have not seen. A channel's thread can be followed and unfollowed;
  a reply in a chat's thread can go to the chat as well. Unsent text stays with its thread
- Formatted messages, as Teams' composer: Format (Ctrl+Shift+X) shows bold, italic, underline,
  strikethrough, code, bulleted and numbered lists, quote and Insert link; Ctrl+B, Ctrl+I and
  Ctrl+U work anyway. With the bar shown Enter starts a new line and Ctrl+Enter sends; lists go
  on with Enter and end on an empty item. Edit keeps the formatting (offered when the box can
  hold all of the message: not for colours, sizes, tables or a quoted message)
- Voice messages in chats: the microphone button records, with Discard and Send; a voice message
  plays in the conversation. A recording ends when it goes out of sight (another chat or page, the
  window hidden) and waits in its chat to be sent or discarded
- Schedule Send in chats (work accounts): the clock beside Send appears once there is text and asks
  for the day and time. Teams keeps the message and sends it, also when Conflux is closed. "1
  scheduled message" above the box lists what waits, with Send Now and Delete. Replies, attached
  files and channel posts cannot be scheduled here
- Remind Me in a message's menu (work accounts): Now, Later Today, Tomorrow, Next Week or a time of
  your own. A notification opens the message when it is due. Reminders in the main menu lists
  them, with Complete and Remove. They are kept in the Teams account
- Saved messages (work accounts): Save This Message in a message's menu puts a small bookmark on
  it. Saved Messages in the main menu lists them, newest first; a click opens the message, fetched
  when it is not loaded. They are Teams' own, so its other apps show the same, and only you see
  them
- Pinned messages (work accounts): Pin for Everyone in a message's menu. A bar above the messages
  shows what is pinned, one at a time, with Unpin; a click on it opens the message. Everyone in the
  chat can pin and sees it, up to 10 in a chat. In a channel only posts can be pinned, not
  replies, and Conflux asks first, as Teams does. Teams lists a channel's pinned posts in its
  details, which Conflux does not have, so they are in the same bar here
- @mentions: typing "@" lists the chat's members (and Everyone in a group chat); in a channel
  also the channel, its team and the team's tags; then people from the directory, each with a
  line saying what it is (job title or email, Channel, Team, Tag); arrows, Enter or Tab pick,
  Escape closes
- Sending, drafts per conversation (formatting kept), failed sends come back
- By keyboard: Shift+Tab from the box goes to the last message in view, the arrow keys go from
  message to message, Tab goes through one message's text and buttons
- On a message under the pointer or with the keyboard on it: Teams' default reactions (👍 ❤ 😆
  😮), More reactions (any emoji, with skin tones, from GTK's emoji picker) and More options (also
  right-click, Menu or Shift+F10):
  Reply, Forward, Copy text, and on your own messages Edit and Delete. Reply quotes the message in
  a chat and answers in the thread in a channel. Delete leaves "This message has been deleted."
  with Undo. A click on a reaction under a message adds yours or takes it back
- Forward (work accounts), as in Rusty Teams: a dialog shows the message and finds any chat or
  channel as you type (arrows and Enter pick); "To:" holds the choice until cleared, a message
  can go along, and "Forwarded to …" with Open follows. Teams' refusal stays in the dialog. In
  the demo the forward lands in the chosen demo chat. In a chat, Forward › Multiple messages
  puts a check before each message and "2 selected", Cancel and Next in place of the box: up to
  5 messages with 5 pictures at most go, oldest first; a check that cannot be checked says why
  (Rusty Teams' words), and Escape ends the checking
- "Name is typing..." under the messages, and Teams hears when you type (every 20 seconds at most)
- Read receipts in chats, as in Rusty Teams: beside each message you sent a small check
  ("Sent") until someone read up to it, then an eye: "Seen" in a 1:1 chat, "Seen by" the names
  or "Seen by everyone" in a group, in Rusty Teams' words as its tooltip and for screen readers.
  Meeting chats only say Sent. Read when a chat opens and live after Teams' read receipt events.
  Preferences › General › Read Receipts is Teams' own setting, saved to the account (one save
  at a time; a save Teams refuses puts the switch back, with a toast); while it is off none show
- Paste a picture (a screenshot, Copy Image in a browser, a picture file copied in Files) into the
  message box: it goes out as part of the message, as in Teams, and is not saved on this computer.
  One too large for that (20 MB in a chat, 1 MB in a channel) goes as a file. Other copied files
  are attached. Work accounts only; an edit takes no pictures.
- GIF next to the message box searches GIPHY through Teams' own search, and shows what is popular
  before you type. The GIF you pick waits above the box and goes out as Teams sends it: the message
  points at it on GIPHY, nothing is uploaded. The pictures come from GIPHY's own servers. If your organization turned GIFs off, it says so. Work
  accounts only, in chats and channels that exist already.
- Video files (MP4, MOV, WebM, MKV, AVI, M4V) play in Conflux's own player, here, in the Shared dialog
  and in a channel's library: a click saves the file to Downloads, then plays it; the next click plays
  the saved one. Clips sent in Teams show their picture with a play sign and play the same way; the
  player's Save As… keeps one. Space plays and pauses, Left and Right skip 5 seconds, M mutes, F or F11
  fills the screen. A kind of video this computer cannot play can be opened in another app. Meeting
  recordings still open in the browser. With a personal account only the clips play here.
- The Stickers tab beside the GIFs has Teams' own stickers by category, with a search. One goes out
  as Teams sends it, by its address on Microsoft's server. Memes and some others (Office Drama,
  Designers, Devs, Legal) take a text of your own first and go out as a picture; Teams' fonts for
  them, Comic Sans MS and Impact, are used when installed. The catalogue is Rusty Teams' file.
- GIFs and animated WebP pictures move in messages. They stand still out of sight, in a window you do
  not see, and with GNOME's animations turned off (Settings › Accessibility).
- Attach (or drop files on the conversation): files go up with the message, into your OneDrive
  for chats and the channel's folder for channels, as Teams does; a bar above the box shows
  each file's upload
- New chat (pencil button, Ctrl+N): pick people from your chats or the directory in "To:", name a
  group if you like; the first message makes the chat. One person you already chat with gets
  the message in that chat
- The people of a group or meeting chat, from the button with their number in its header: Add People
  with no history, that of the last days or all of it, Remove From Chat and Leave Chat from three
  people on, as in Rusty Teams; a click on someone opens your chat with them. A group chat can be
  named and get a PNG or JPEG picture, which the chat list shows. In a 1:1 chat Add People opens
  New Chat with both of you and the people picked. Not in personal accounts
- Change Picture in the menu behind your picture: a PNG, JPEG or GIF of up to 4 MB, cut to a square,
  if your organization allows it. Remove Picture puts your initials there, as Teams does. Not in
  personal accounts
- Live updates over the Teams realtime socket, read state synced to Teams. As in Rusty Teams,
  a live start that fails waits longer each time (up to 5 minutes, with jitter, from the start
  again after the computer wakes, the network comes back or a sign-in finishes); while live
  updates arrive the chat list is read every 3 minutes and everything every 10 (else every 2).
  The first connect reads the chat list again when the first read began before it, a reconnect
  or message loss reads everything. Chats listed without their last line get it after a sync.
  When Microsoft refuses to renew the session for live updates, the app asks for a sign-in even
  while chats still load
- Sign-in, as in Rusty Teams: Microsoft's request for a sign-in opens the browser window once
  until the app is online again, so a window you closed stays closed and the banner's Sign In
  opens it. If the window does not open, the browser is restarted once, then the hidden browser
  comes back and the banner offers Try Again. A finished sign-in ends the token waits of every
  session (also the calls') and live updates and a sync start again at once
- Desktop notifications for chats and channel @mentions; clicking one opens the conversation,
  also one the lists do not show yet. Channel Notifications in a channel's menu is Teams' own
  setting, as in Rusty Teams: Banner and Activity (every post notifies, here too), Activity Only
  or Off, with or without thread replies. A hidden channel only notifies for a mention of you
- The unread count on the dock icon (Ubuntu Dock, Dash to Dock, Plank, KDE's task manager), over
  the Unity LauncherEntry D-Bus signal, with Rusty Teams' rule: new activity plus chats with
  new messages (muted ones left out). Not in `--demo`
- Audio calls, on the Teams call engine from `crates/calling`:
  - the call button in 1:1 and group chats (Alt+Shift+A) rings the chat's people; the Echo chat
    starts Teams' test call
  - Meet Now in a group chat (Alt+Shift+V), as Teams': opens the chat's room without ringing
    anyone, with the camera as last chosen before joining; the others see the call in the chat.
    While a call runs in the group, both buttons join it through the pre-join screen. The phone
    button is the only one that rings a group, and says so; when Teams does not answer whether a
    call runs there, it rings nobody. Rejoin on a group call's end page never rings anyone
  - a call window, as in Teams: people with a speaking ring and a muted badge, the call's state
    and length, Mute (Ctrl+Shift+M) and Leave (Ctrl+Shift+H), from any window. While the
    microphone still starts or did not start, the unmuted Mute button is dimmed and says why
  - push to talk, as in Rusty Teams: hold Ctrl+Space while muted to talk, let go to be muted
    again; "Unmuted – release Ctrl+Space to mute" shows on the stage meanwhile. It works in the
    main window and the call window, not while typing in a text field. Wayland gives apps no
    global keys, so only while a Conflux window has focus
  - microphone menu on the mute button's arrow: pick the microphone, a live level row, noise
    suppression, automatic mic sensitivity and music mode; speaker menu next to it
  - incoming calls ring with Teams' ringtone, a ring window and a notification with Decline and
    Accept (Ctrl+Shift+D / Ctrl+Shift+S); a missed call leaves a notification
  - the screen stays on and the computer awake during a call, also while one is on hold
  - ringtone, ringback and end tones play on the speaker chosen for calls. Preferences ›
    Devices › Secondary ringer (Rusty Teams' words) picks another speaker that also plays the
    ringtone: not when the call speaker is that device, nor while it is not connected (the
    choice stays, "(not connected)"); found by its name when the system gives it a new id
- Video: the Video Call button of 1:1 chats (Alt+Shift+V), camera on and off (Ctrl+Shift+O) with the camera
  picked on the camera button's arrow, video in the people's tiles, your own video in the corner,
  and Audio or Video to answer a video call (Ctrl+Shift+S / Ctrl+Shift+A)
- Camera backgrounds and effects, as in Rusty Teams: the camera button's arrow has Effects
  (Mirror My Video, on by default and only in your own view; Auto Framing; Adjust Brightness;
  Soft Focus) and Background (None, Blur, Choose Background…); Ctrl+Shift+P turns Blur on or
  off in a call. Choose Background…, the pre-join screen's picture button and Preferences ›
  Devices › Background open a grid of thumbnails: None, Blur, Microsoft's default pictures and
  up to six of your own (Add Image…, a JPG or PNG from the file chooser). Microsoft's pictures
  are downloaded at run time into `~/.local/share/conflux/call-backgrounds` (nothing of
  Microsoft's ships with the app); until a chosen one is there the camera stays covered.
  Preferences › Devices also has the effect switches (they follow changes made in a call, and
  each changes only its own effect), Soft Focus Strength (Low, Medium, High) and a camera test,
  which runs only while the page is shown, gives the camera to a call that starts ("Camera is in
  use by the call") and takes it back when the call ends. A picture that cannot be used keeps
  the camera covered and the pre-join preview and the camera test say so. The choice is saved per account under Rusty Teams' keys and applies from the start of
  every call, on the pre-join preview and in the camera test. The effects work on the camera's
  frames only while some are on, and stop with the camera; framing, brightness,
  soft focus and the background go to the others too, the mirror only to your own view
- A shared whiteboard in a meeting: the stage says "Name is sharing a whiteboard" with Open in
  Browser (a shared screen comes first); More › Whiteboard opens the shared board, or asks
  Teams for one and opens it in the browser
- Screen sharing (Ctrl+Shift+E): on Wayland through the system's screen picker (Share entire
  screen, Share a window...), on X11 from a list. A banner shows what you share, with Stop
  sharing. Someone else's shared screen takes the stage, the people move to a strip below it.
  As in Rusty Teams it zooms from 100 % to 400 %: Ctrl+scroll (or a touchpad pinch) around the
  pointer, Alt+Shift+= and Alt+Shift+- around the middle, from any Conflux window; a drag pans
  the zoomed screen up to its edges; a chip with the zoom level (Reset Zoom, Alt+Shift+0) fits it
  again, as does a new size of the stage. Pop Out, beside More, moves the share into a "Shared
  Content" window of its own, sized to the share's shape (at most 960 by 600), which zooms the
  same way; the stage says "Shared content is open in its own window" with Bring Back. Closing
  that window brings the share back, and it closes when the share or the call ends
- Joining meetings: Join in a meeting chat's header (green with a call icon while the meeting
  runs, also in channels and in the open group chat while a call runs there), Meet Now in a
  channel's header while no meeting runs there (as Rusty Teams: the call joins the channel and
  Teams posts "Meeting started"), Teams meeting links in
  messages, and "Join With a Meeting ID" in the
  main menu (the ID field also takes an invitation link). The pre-join screen shows your camera,
  turns camera and microphone on or off and picks the devices before "Join now"; the choices are
  remembered. A meeting with a lobby shows "Waiting in the lobby..." until you are let in
- In meetings and group calls: Raise your hand (Ctrl+Shift+K, the button stays lit until you
  lower it) and React (like, heart, applause, laugh, surprised). Raised hands show on their
  tiles with their place in the queue; reactions, yours included, float over the stage for three
  seconds
- The lobby, for organizers and presenters (Teams' default "Who can admit from the lobby"): a
  bar at the top of the call lists who waits, with Admit and Deny, and Admit all when two or
  more wait; a toast says when someone starts waiting
- Moderation, for organizers and co-organizers of a meeting (as in Rusty Teams; presenters only
  admit): each other person's tile has an options button with Mute (while their microphone is
  on) and Remove From Meeting..., which asks first; Mute Everyone sits above the tiles. Failures
  show as toasts
- Chat during a call: the Chat button opens the meeting's chat (or the chat the call started
  from) beside the call, with everything the main chat view has. A channel meeting's chat is
  the thread of its post in the channel: the panel shows that post with its replies, live, and
  what you write goes in as a reply. The post is the one the join link names, or else the
  newest post in the channel whose join link names itself
- Live captions in meetings, as in Rusty Teams: Turn On Live Captions in the call's More menu
  (Alt+Shift+C). Teams' captions service joins the meeting; the two newest lines show over the
  bottom of the stage on a dark band, the speaker in bold, growing word by word while Teams
  recognizes them and fading four seconds after the last word. Spoken Language in the same menu
  tells Teams which language is spoken (the 57 Teams offers, by their own names); a recording
  starts in the one picked, else in the system's
- The live transcript: Show Transcript in the More menu opens it beside the call, in the Chat
  panel's place (and turns the captions on, which it is made of): everything said since, who said
  it and when, with a search and Jump to Latest. It lasts as long as the call
- Recording and transcription, as in Rusty Teams: Record and Transcribe in the call's More menu
  (meetings, group and 1:1 calls) offers Start Recording (with its transcript), Record Audio Only
  and Start Transcription Only; while something runs, Stop Recording, Stop Transcription or Stop
  Both, which ask first. Who may is Teams' rule, checked in its order: not attendees (organizers,
  co-organizers and presenters may), the meeting's "Who can record" option, not in a meeting of
  another organization, and your organization's recording policy, for calls and meetings apart.
  What you may not use is greyed out with Teams' reason under it, and "Starting…" while the
  recorder joins. While a meeting is recorded or transcribed the call's header says Recording,
  Recording audio or Transcribing, as Teams shows everyone. Where the organization asks for
  consent, "This Meeting Is Being Recorded" keeps microphone and camera off until you accept
- Recap, Teams' tab of a meeting chat with a recording (the header button): pick the meeting, then
  its recording (length, Audio only, when it expires, as a warning within a week; Play in the
  browser, Download with a save dialog and progress, and Delete for its organizer, which asks
  first), its transcript with a search that marks the hits and Download .vtt and .docx, who
  attended (how many, how long on average; Name, Role, Joined, Left, Duration and each visit, or that the organization turned the reports off), and
  the files shared in the chat. A meeting that was only transcribed shows its transcript without
  a recording. Listing a chat's recordings reads its whole history, so it runs once per chat and
  session until a new recording arrives. A recording's "Recording is ready" line in the chat has
  Rusty Teams' View Recap, which opens the Recap at that meeting; where the Recap does not list it
  (or in the chat beside a call), the recording opens in the browser, as Rusty Teams does.
  Clicked while the chat's recordings are still being listed, it waits for the list
- Call health, as in Rusty Teams: once the engine measured the network (every two seconds),
  signal bars and a shield show in the call's header; three grey bars on a good network, two
  amber on a poor one, one red on a bad one (the engine's rules: poor after five seconds of 5 %
  loss, 400 ms round trip or 30 ms jitter, bad after five seconds of 10 % loss or 500 ms, one
  step better after ten good seconds). Clicking them opens Call health: Quality, Packet loss,
  Round trip, Jitter, Sent and Received, and under Encryption "Secured by Teams encryption"
  with the DTLS-SRTP cipher and the media path (direct to the other person, or via Microsoft's
  media server). While the network is poor or bad a banner says "Your network is unstable.
  Turning off incoming video may help." with Turn Off Incoming Video and Close; while incoming
  video is off the More menu has Turn On Incoming Video. While a background is on and the
  engine says the computer holds the video back, Rusty Teams' second banner says "Your computer
  is overloaded. Turning off video effects may help." with Turn Off Effects (background, framing,
  brightness and soft focus off; the mirror stays) and Close
- The meeting timer, as Teams' shared countdown: Timer… in the call's More menu asks for the minutes
  (1 to 100); the time left then shows in everyone's header, amber near the end and red over time.
  A sound plays when it reaches zero. Its menu there has Pause or Resume, Reset and Cancel Timer. Organizers, co-organizers and
  presenters change it, attendees only see it
- Notices when someone in the meeting muted you and when you speak while muted, the latter with
  Unmute
- Breakout rooms, for participants: when the organizer opens your room you move there, and back
  when it closes; Return to Main Meeting in the More menu goes back earlier. You join muted, as in
  every meeting (main menu › Simulate Breakout Room in `--demo`)
- Hold and transfer in 1:1 calls, from the call's More menu: Hold and Resume, and Transfer... to
  someone from your 1:1 chats, either Transfer now or Consult first (the call waits on hold while
  you talk to them, then Transfer or Resume)
- A second call: answering one puts the call you are in on hold. The bar at the top names it, with
  Resume (the calls change places) and Leave; when the open call ends, the other one comes back, on
  hold until you resume it. A third call keeps ringing until one of the two is over,
  and so does a second one while you are in a breakout room
- Breakout Rooms in the More menu, for the organizer of a meeting: create up to 50 rooms and
  spread people over them (evenly or by hand), open and close them, add, rename and delete rooms,
  send an announcement to the open ones, and the rooms' settings with a time limit
- Merge Calls in the More menu brings the person on hold into the open 1:1 or group call. For two
  1:1 calls Teams makes a group chat with everybody first
- Other people's presence: a dot on 1:1 chats in the list (not muted ones), live, with the
  status as its tooltip and under the name in the chat header ("Available", "In a call"); the
  last one known shows at start. Each state has its own shape as well as its colour: a disc for
  available, a square for busy, a bar for do not disturb, clock hands for away, an arrow for out
  of office, a ring for offline. Someone out of office who is active shows both in words
  ("Available, Out of office"). Screen readers hear it with a chat's unread and muted signs
- Your Teams status: your picture with the presence dot in the sidebar header; Available, Busy,
  Do not disturb, Be right back, Appear away and Appear offline, a duration, Reset status and a
  status message. They are saved to the Teams account, so every Teams client shows them
- Schedule Out of Office, as in Teams (Microsoft's support page "Schedule an out of office status
  in Microsoft Teams"), in the status menu and Preferences › General: Turn On Automatic Replies,
  the reply to your organization (needed to turn them on, as in Teams), Send Replies Outside My
  Organization to Only My Contacts or All External Senders with its own reply (needed while on; Copy Reply copies
  the first one; Teams leaves that to copy and paste), and Send Replies Only During a Time
  Period with a start and an end (the end must come after it). They
  are Outlook's automatic replies, read and saved in your mailbox through Graph
  (`/me/mailboxSettings`), the messages as plain text (escaped into Graph's HTML, read back
  without tags). The times are picked in the computer's time zone and written in the
  mailbox's, or in UTC where that zone is unknown or the time happens twice there. Teams shows
  you Out of office while they are sent; your status is read again after a save. A guest
  organization's Preferences say they belong to the home organization; a personal account has
  none. In `--demo` they start off, are kept for the session and show you Out of office while
  in effect
- Organizations, as in Rusty Teams' account menu: with more than one (your home organization
  and those where you are a guest) the status menu lists them, the open one checked, guest ones
  as "Name (Guest)", the others with their count of chats with new messages and a warning sign
  when they need a new sign-in (also on your picture), or a muted bell when the network's proxy
  blocks their live updates, so nothing new is counted. Picking one switches to it: its own cache
  (`cache-<tenant id>.sqlite3` beside `cache.sqlite3`), a new Teams session and sync for its
  tenant, and every view reloads. A guest organization has no Calendar tab, chat files go to your
  home OneDrive and calls keep ringing on the home organization; as in Rusty Teams, its call
  devices and microphone settings are the home organization's. One that cannot connect offers
  "Back to <home organization>". The open one is kept in `orgs.json` for the next start. Unlike
  Rusty Teams, a switch is refused during a call (the call window belongs to the main window), and
  a guest org that refuses you is left to "Back to" rather than left on its own
- Calendar, a sidebar tab as in Teams: a month to pick a day (in a narrow window the day's view
  opens, with Back to the month) and the meetings of the next seven days with Join from five
  minutes before the start; Day, Work Week, Week and Month views with
  overlapping meetings side by side, all-day events as bars, the now line, busy, tentative, free
  and out of office looks; meetings in the color of their first Outlook category that has one
  (the mailbox's master categories, read once), in the grid and as a bar in the agenda, as in
  Rusty Teams and Teams; a meeting's details with Join, Copy join info, Chat with
  participants, Accept / Tentative / Decline, attendees and the description; delete your own, or
  cancel it with a note to everyone invited, one occurrence or the whole series;
  Forward a meeting someone else organizes (Forward Occurrence and Forward Series for
  one of a series), as in Rusty Teams: "Forward meeting" or "Forward series" finds people as New
  chat does, with "Add a note (optional)", and Outlook sends them the invitation (in the demo
  nothing is sent; the Weekly sync is one of a series); New meeting (title, people from your chats or an email address, date, start, end,
  repeat with its last day (Teams' proposal until you pick one), show as, details; always with a Teams link), also by clicking free time in the grid;
  Propose New Time for the meetings of others that take proposals, as in Rusty Teams: your answer
  (Tentative or Decline) goes to the organizer with another time and a message. Not for whole days
  or meetings over midnight.
  Edit for the meetings you organize, as in Rusty Teams: title, people, date and times, show as
  and details in the same form. Only what you changed goes to Teams, which tells everyone invited;
  the join link, booked rooms and who is optional stay. Of a series only that one meeting changes.
  Changed details go out as plain text. The times of an all-day event, and of one longer
  than a day or without a length, stay as they are. A meeting that is also in a Google or CalDAV calendar has no Edit;
  Meet now. Meetings remind 5 minutes ahead and at the start with a notification that joins.
  The calendar is cached for the next start
- Settings laid out like Teams': General (with the notifications), Devices (speaker, microphone, test
  call, audio processing, camera, background, effects and a camera test). Device, microphone and
  camera effect choices are shared with the call menus and saved
  per account, in the Rusty Teams format
- Runs in the background after the window is closed (Preferences › Run in Background); Quit is in
  the main menu while it does. Start on Login, also without a window (Start in Background)
- A tray icon, as Rusty Teams' on Linux, where the desktop has a tray (KDE Plasma; GNOME with the
  AppIndicator extension): a dot on it while chats have new messages (muted ones left out). Its
  menu has Open, your status (the choices, Duration and Reset Status, saved to Teams like the
  status menu's), Notifications (Preferences) and Quit, which asks first during a
  call, in the main window. Clicking the icon (a double click in GNOME) hides or shows the
  window; closing the window then hides it to the tray. Without a tray nothing changes; the icon
  comes when a tray appears. `--demo` has none, as Rusty Teams' demo, so it does not stand in for
  a real instance
- Adaptive layout down to 360 px, light and dark style, system accent color
- A personal account: its chats and messages (synced every eight seconds, as Rusty Teams'
  personal path; scrolling up loads older ones), sending, quote replies, reactions, edit, delete
  and undo, read receipts,
  pictures in messages, profile pictures and other people's presence, notifications. Teams Free
  does more, but the personal path has none of it yet, so per `GUARDRAILS.md` its window has no
  Activity, Teams or Calendar tab, no New Chat, no calls, meetings, Join or Recap, no status
  (the account menu is your picture and name), no files to attach or download (they open in
  the browser) and no @mentions; Preferences has no Devices page

Not yet: Google and CalDAV calendars, the account's other Outlook and group calendars (Rusty
Teams' calendar picker), Flatpak; from Rusty Teams' calls,
caption size and position. Per `GUARDRAILS.md` there are no buttons for these until they work.
Starting a call or joining a meeting while in another call is not possible here; Rusty Teams 0.13.0
puts the first one on hold then too.

In `--demo`, calls are scripted (nothing is sent and no audio device, camera or screen is
opened) and the main menu has "Simulate Incoming Call". In demo chats your message is seen by
whoever wrote after it (the Echo Bot's reply makes it "Seen"), and reactions the chat service
has no key for fail as they would on a real account. The "Weekly sync" chat has a running
meeting and "Lunch crew" a running group call; Jonas' chat has a meeting link, and that meeting (like any meeting ID) waits in the lobby
for a few seconds. In a demo meeting the second person shares a screen from 10 to 45 seconds in
(as in Rusty Teams' demo), to zoom, pop out and see the share end; in a demo group call from
6 seconds on. Live captions in a demo meeting show what the person talking says, word by
word until the sentence is final. You organize the demo meetings, so Record and Transcribe starts
a recording or transcription (after three seconds of "Starting…") and stops it, and the header
follows. Every demo call measures a made-up network that is poor from 10 to 30 seconds in (every
two minutes), so the amber bars and the unstable network banner show from about 16 to 40 seconds;
with your camera on the computer is made up to be overloaded from 40 to 70 seconds in, so the
overloaded-computer banner shows from about 45 seconds while a background is on. The demo's
camera is a test pattern: the pre-join preview, the camera test and your video in a demo call
run it through the real effects (segmentation, blur, picture, framing, brightness, soft focus,
mirror), but the person model finds no person in it, so Blur and pictures cover most of the
pattern rather than a person's surroundings. Its twelve background pictures are made-up
gradients painted into the demo's own temporary folder, removed when the app quits. In a demo meeting the
first person shares a whiteboard (example.com) from 5 to 60 seconds in, under the screen share,
and More › Whiteboard opens a made-up example.com board. The Weekly sync chat's Recap has its last three meetings, a week apart, each with its
"Recording is ready" line in the chat: the oldest
recorded only its sound and the older two expire within the week; a download writes a short note
and Delete takes one out for the session. In Platform Team › General the "Sprint review" post is a running
channel meeting, joined from its link or the channel's Join; the call's Chat button opens that
post's thread, where replies go, as Rusty Teams sends them (the running meeting names its post,
as Teams' does; a channel meeting whose link and meeting name no post has no Chat button). The account is also a guest in
Northwind Traders (its own chats and a team, two unread in the status menu) and in Fabrikam, which
asks for a sign-in and offers the way back. `--demo-personal` is the demo as a personal account
(Rusty Teams' `seed_personal`): the same people's chats without the Echo bot, the meeting chat,
files and meeting links, and none of the hidden views.

## How it is built

```
GTK main loop                               tokio runtime (src/runtime.rs)
───────────────────────────────────────     ─────────────────────────────────────────
ui/window.rs  ui/sidebar.rs                 backend/live.rs   session → SyncEngine,
ui/conversation.rs  ui/composer.rs            realtime loop, refresh loop, commands
    │  reads the cache directly (Store)     backend/personal*.rs  personal: page fetch
    │                                       backend/browser_host.rs  sign-in browser
    │  sends Command ────────────────────►  backend/demo.rs   seeded temp cache
    ◄──────────────── Event (async-channel)
ui/call/  call window, rings, devices       calls/launcher.rs  CallEngine (crates/calling)
    │  CallCommand ──────────────────────►  calls/demo.rs      scripted calls
    ◄───────────────── CallUpdate (per call)
```

- The UI reads from `Store` synchronously (fast SQLite reads) and sends everything that touches
  the network as a `backend::Command`. Changes come back as `backend::Event`s.
- `backend/browser_host.rs` is a trimmed port of `crates/app/src/linux_browser.rs` and
  `backend/live.rs` follows `crates/app-state/src/backend.rs`. Those upstream files carry
  GPUI types, so they cannot be shared as they are. When upstream changes its sign-in or sync
  supervisor, port the change here too. `calls/launcher.rs` is the same for
  `crates/app-state/src/call/launcher.rs`.
- `files.rs` holds what is pure about shared files (names in Downloads, size labels, the Shared
  list, the library's order and labels, and the search's matching: `fold`, `Query`) after `crates/app-base/src/downloads.rs` and
  `channel_files.rs`; `ui/files.rs` draws the cards, pictures and the Shared dialog after
  `crates/app/src/views/attachments.rs` and `shared_tab.rs`, and `ui/library.rs` a channel's
  library in it after `views/conversation/shared.rs`. `backend/library.rs` talks to the library;
  the demo's libraries are made up in `backend/demo.rs`.
- `calendar.rs` holds the calendar's rules without GTK (views, the grid layout, the agenda, the
  New meeting form, reminders) after `crates/app-call-model/src/{week_grid,agenda}.rs` and
  `crates/app-state/src/call/{schedule,reminder}.rs`; `backend/calendar.rs` talks to the Teams
  calendar and keeps the demo's week; `ui/calendar/` draws it.
- `orgs.rs` holds the organizations' rules without GTK (the `orgs.json` format, which cache
  file, the switcher's rows, unread counts and sign-in signs) after `crates/app-base/src/orgs.rs`
  and `crates/app-state/src/org_actions.rs`; `backend/org_watch.rs` keeps the other orgs live
  after `crates/app-state/src/org_watch.rs`. Rusty Teams restarts the app for a switch; here
  `Backend::switch` stops the open org's loops, keeps the sign-in browser and the call engine,
  and a new window replaces the old one.
- `account.rs` is work or personal for an account folder and what each offers, after
  `crates/app-base/src/{account_context,capabilities}.rs`; `ui/first_start.rs` is the email
  question of the first start and Switch Account after `crates/app/src/views/cold_start_email.rs`,
  and `switch_account.rs` decides what an email opens and removes the old account. For a personal
  account `backend/live.rs` starts `backend/personal_sync.rs` (Rusty Teams'
  `crates/app-state/src/personal_sync.rs` as it is, with Conflux's events) and
  `backend/personal.rs`, the rest of Rusty Teams' personal path (send and quote from
  `outbox.rs`, edit, delete, reactions, read receipts, pictures and presence from
  `app_state.rs`), every request a page fetch in the sign-in browser's `teams.live.com` tab.
  Windows and menus ask `Backend::capabilities()` what to show.
- `ui/call/model.rs` turns the engine's `CallUpdate`s into what the call window shows and is
  tested without GTK. Texts are the Teams ones the Rusty Teams call view uses.
  `ui/call/push_to_talk.rs` is Rusty Teams' push to talk
  (`crates/app-call-model/src/push_to_talk.rs`) with the keys for both windows.
  `ui/call/captions.rs` keeps the caption lines and the transcript after
  `crates/app-call-model/src/{model,transcript}.rs`; the engine (`calling::captions`) invites
  Teams' captions bot and reads its results. `ui/call/recording.rs` decides who may start or
  stop a recording or transcription and what Record and Transcribe offers, after
  `crates/app-call-model/src/{record_rights,recording_menu}.rs`; the engine's recorder bot does
  the rest. The org's policy comes from `Backend::recording_policy` (Rusty Teams'
  `record_load.rs`). `ui/call/share_view.rs` is the shared screen's zoom and pan without GTK,
  after `crates/app-call-model/src/share_view.rs`; `ui/call/share_stage.rs` draws it after
  `crates/app/src/views/{call_stage,call_pop_out}.rs`: the screen is an overlay child of a
  clipping `GtkOverlay` placed by `get-child-position`, so a zoom changes no size, and the
  pop-out window takes the same widget while the stage shows Bring Back. `ui/call/health.rs`
  is call health after `crates/app/src/views/call_health.rs` and
  `crates/app-call-model/src/health.rs`: the banner's rules and the texts (tested), and the
  header button with its popover and the banner; the level itself comes from the engine
  (`calling::health`). `calls/effects.rs` holds the camera background and effect rules without
  GTK (the saved values, your pictures, Microsoft's library and its downloads, the demo's
  pictures, putting a choice on a preview's `BlurSettings`; tested); `ui/call/backgrounds.rs` is
  the shared choice in `CallUi`, the picker and Add Image….
- `out_of_office.rs` holds the automatic replies without GTK (Graph's JSON both ways, the
  messages' HTML and text, the times' zones and the form's checks); `backend/out_of_office.rs`
  reads and saves them, `ui/out_of_office.rs` is the dialog.
- `recap.rs` holds the Recap's rules without GTK (labels, expiry, the transcript search, file
  names, the listing cache, the demo's recordings) after `crates/app-base/src/{recap,demo_recap}.rs`;
  `backend/recap.rs` reads and deletes through `chatsvc::Recap` and saves the files, and
  `ui/recap.rs` draws the dialog after `crates/app/src/views/{recap_tab,conversation/recap}.rs`.
- Call tones come from the Teams CDN, as in Teams, and are cached in
  `~/.cache/conflux/sounds`; until then (and in the demo) the freedesktop phone sounds
  play. GStreamer plays them.
- `tray.rs` is the tray icon after `crates/app-base/src/notify/platform/linux_tray.rs`: a
  StatusNotifierItem over D-Bus through `ksni`, as there (Rusty Teams' `tray-icon` crate needs
  GTK 3 on Linux, which cannot load into a GTK 4 process). It runs on the tokio runtime and
  hands what is picked to the GTK main loop; status items go through the status menu's actions.
  The item's bus name has the process id. Its icons are
  `data/icons/hicolor/symbolic/apps/*-symbolic.svg`; from the source tree the host reads them
  there (`IconThemePath`).
- `badge.rs` is the dock's unread count after `crates/app-base/src/notify/platform/linux_badge.rs`:
  the `com.canonical.Unity.LauncherEntry` `Update` signal for
  `application://io.github.wolfanger.Conflux.desktop`, sent on a change and again when a dock
  (`com.canonical.Unity`) appears.
- `backend/live_backoff.rs` is `crates/app-state/src/live_backoff.rs` as it is (doubling waits
  with jitter, noticing a wake from sleep), used by the live start and `backend/org_watch.rs`.
- Lists use `GtkListBox` over a `gio::ListStore`; `ui::splice_diff` replaces only the changed
  middle of a list, so a new message does not rebuild the rest.
- App settings live in `~/.config/conflux/settings.json` (no GSettings schema to
  install for `cargo run`). They are app-only settings, never stored in the Teams account.
  Call devices and microphone settings are kept in the account's cache, like Rusty Teams does.
- Texts go through gettext (`src/i18n.rs`, text domain `conflux`): `gettext("…")`,
  `pgettext("context", "…")` for a short word that could mean two things, `tr!("Hello, {name}",
  name = …)` for named placeholders that are filled after translation, and `trn!(one, many, n, …)`
  for plurals. A `const` text is a function or a `gettext_noop("…")` key (with a context,
  `pgettext_noop("context", "…")`) translated where it is shown. Demo content, log messages and
  Teams protocol values stay English. The system lines of a chat ("Ann added Bob to the
  chat.") are built again from the event's data (`src/system_lines.rs`), as teams-core writes them
  in English. The chat list keeps teams-core's fixed texts ("Sent a file") in English and shows
  their translation.
- `format.rs` writes every time and date on screen: times follow GNOME's 12/24-hour setting
  (Settings › System › Date & Time) as it changes, names of days and months the region format
  (`LC_TIME`; Settings › System › Region & Language › Formats), which can be another language
  than the app's. `format::decimal` gives a number the region's decimal separator. What goes to
  Teams or to disk never comes from there.

## Translating

Conflux is translated into French, German, Italian and Spanish (`po/LINGUAS`); any other
language shows English. It follows GNOME's language (Settings › System › Region & Language). A
wrong or odd translation is a bug: report it in an
[issue](https://github.com/wolfanger/conflux/issues) with the language, the text and where it
shows.

The texts are in `po/conflux.pot`, made from the sources, the desktop file and the metainfo.
After changing texts, regenerate it (needs an xgettext that reads Rust; tested with GNU
gettext 1.0):

```sh
crates/gnome/po/update-pot.sh
```

To add a language, e.g. Dutch, and to bring one up to date:

```sh
cd crates/gnome/po
msginit -l nl_NL.UTF-8 -i conflux.pot -o nl.po   # then translate nl.po
echo nl >> LINGUAS
msgmerge -U nl.po conflux.pot                    # later, after update-pot.sh
msgfmt --check --check-accelerators=_ -o /dev/null nl.po
```

`cargo test -p conflux` fails when a language in `LINGUAS` misses a text or a placeholder. Leave
`translator-credits` empty, or fill it with the names of the translators for the About dialog.

Keep `{name}` placeholders as they are; their order may change. `install.sh` compiles every
language in `LINGUAS` to `share/locale/<language>/LC_MESSAGES/conflux.mo` and merges the
translations into the installed desktop file and metainfo. The app finds them next to its
`bin` folder, so `cargo run` shows English; to try a translation, install it into a prefix or
copy the binary to `<prefix>/bin` beside `<prefix>/share/locale`, and run it with e.g.
`LANGUAGE=it`.

## Keeping up with upstream

```sh
git fetch --no-tags upstream
git merge upstream/main       # backend fixes; conflicts stay in README.md and AGENTS.md
cargo test -p conflux
```

After merging an upstream release, update `BASED_ON` in `src/main.rs`; the About dialog shows it.

## Releasing

Conflux has its own version, separate from Rusty Teams' workspace version: new features raise the
middle number (0.2.0 to 0.3.0), a release with only fixes the last one (0.2.0 to 0.2.1). The
version is `version` in `Cargo.toml`. The rest follows it:

1. Set the version, add a `<release>` with the changes at the top of the metainfo, and run
   `cargo update -p conflux --offline` for `Cargo.lock`.
2. Run `po/update-pot.sh` and translate the new texts ([Translating](#translating)).
3. Commit, then run `packaging/conflux/build-release.sh`. It stops when the version is not the same
   everywhere, and builds the program and the `.deb` for Ubuntu 26.04 and newer into `dist/conflux/` in a
   container (needs docker).
4. Tag that commit `v<version>`, push both, and attach the files in `dist/conflux/` to the GitHub
   release.
5. Update `pkgver` and the checksums of the AUR packages `conflux-teams` (from source) and
   `conflux-teams-bin` (the program built in step 3).

Rusty Teams' tags have the same form (`v0.12.0`). Fetch upstream with `--no-tags`, or they get in
the way of Conflux's own: before step 4, `git log -1 v<version>` must find no tag or this release.
Delete a tag of Rusty Teams with `git tag -d v<version>`; never push one.

The application id is `io.github.wolfanger.Conflux`: `APP_ID` in `src/main.rs`, the file names
in `data/`, and `install.sh`. Until 2026-12-15 the app was Teams RS (`io.github.teamsrsgnome.TeamsRs`,
program and folders `teams-rs-gnome`). On its first start under the new name, Conflux moves the
old cache, preferences, sign-in browser profile and auto-start entry to the new names
(`src/migrate.rs`).
