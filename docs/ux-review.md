# shoulder: UX review

A walk through the desktop app (v0.5.1, Windows) against Nielsen's 10
usability heuristics and Hick's Law (fewer, clearer choices at each step;
progressive disclosure; sensible defaults). It was driven live through the
devtools control port; the live (hosting) and watching-with-a-picture screens
were read from `src/ui/mod.rs`, since going live or watching a real person was
out of bounds.

Severity: 0 = not a problem, 1 = cosmetic, 2 = minor, 3 = major, 4 = catastrophe.

What already works well, and should stay: one main action per tab, a big
primary button with "Enter to …" under it, errors in plain words, the "isn't
live yet, this starts by itself" waiting screen, Remove asking first with the
exact list of what goes, the update badge only when there is one, the quality
summary on the closed drawer, and choices remembered between runs.

## Fixed in this pass

| # | Where | Issue | Heuristic | Sev | Fix |
|---|-------|-------|-----------|-----|-----|
| 1 | Settings → Watch/Host | Text typed in Settings and never saved was used anyway: Watch showed `Server: not a server!!` and watched with it, and it vanished on restart. Settings has a Save button, so unsaved edits shouldn't act. | 4 Consistency, 5 Error prevention | 3 | Leaving Settings without saving puts its three fields back as they were on opening it. Save keeps them. |
| 2 | Settings | No way out without saving except clicking another tab; Esc did nothing. | 3 User control and freedom | 2 | Esc leaves Settings without saving, back to the tab you came from. The hint says so: "Enter to save · Esc to leave without saving". |
| 3 | Watch/Host → Settings redirect | When the server was missing or invalid, the app sent you to Settings with the error but put the cursor in "Your nick", not the field to fix. | 9 Help users recover from errors | 2 | The server address field gets the focus. |
| 4 | Host → Quality & options | Presets and the separate resolution/FPS/Mbps choices showed at once (12 choices). The preset labels left out the bitrate, so the saved 1080p · 60 · 6 Mbps matched none and none was highlighted, though "Balanced (1080p60)" looked like it. | Hick's Law; 1 Visibility of system status; 6 Recognition over recall | 2 | Presets first, with their full values ("Balanced · 1080p 60 fps · 10 Mbps"), plus a "Custom…" chip. The separate choices show only under Custom, which is picked by itself when the saved quality is no preset. |
| 5 | Settings | "Remove from this computer" sat between Version and Diagnostics, so the one action that can't be undone was in the middle of routine ones. | 5 Error prevention | 2 | It's now the last section. |
| 6 | Settings vs Host | Two fields both called "Your nick" held different values (benchy / ivens), with nothing saying how they differ. The Settings subtitle talked only about the server. | 4 Consistency; 2 Match with the real world | 2 | Settings' field is "Your nick when watching", its hint points to the Host tab for the hosting nick, and the subtitle says "Your nick and the server…". (Merging them is proposal P2.) |
| 7 | Whole window | The forms had a fixed width (460/560 px): a narrow window cut them off on both sides, with no way to scroll sideways. | 7 Flexibility; 8 Aesthetic design | 2 | Forms shrink to the window (max width kept), and the window has a minimum size (520×420) below which nothing fits. |
| 8 | Watching bar | In a narrow window Stats and Fullscreen fell off the right edge; the "isn't live yet" line touched the edges. | 7 Flexibility | 2 | The bar wraps onto a second row; the status text has side padding and is centred. |
| 9 | Watch tab hint | "Enter to watch · F11 fullscreen · Esc to come back" taught keys for a screen you're not on yet, and F11 differs from the "Fullscreen (F)" the watching bar shows. | 8 Minimalist design; 4 Consistency | 1 | Just "Enter to watch". The watching screen already shows its own keys. |
| 10 | Host → Camera | Camera's refresh chip was a bare "↻" while Sound's and Device's say "↻ Refresh". | 4 Consistency | 1 | "↻ Refresh" everywhere. |

## Second pass: what to share and what friends hear

The Host tab's two most important choices were the weakest part of the app.

| # | Where | Issue | Heuristic | Sev | Fix |
|---|-------|-------|-----------|-----|-----|
| 11 | Host → Capture | Screens were text chips ("Screen 2 · 1440×2560"), the same as "Window…" and "Device…". You had to read and work out which screen is which. | 2 Match with the real world; 6 Recognition over recall | 2 | "Share" shows each screen as a tile in its own shape (a portrait screen is tall and narrow), its number inside and its resolution under it. Window and Device are tiles of the same height, captioned "one app" and "OBS, capture card". |
| 12 | Host → Window picker | Windows were chips "app — title" cut at 38 characters, wrapping in a grid that was hard to scan. Shoulder's own window was in the list. | 8 Aesthetic design; 6 Recognition over recall | 2 | One row per window: the app's name, its title under it (left out when it only repeats the name), with a radio mark. Shoulder's own window is left out. "↻ Refresh" sits by the heading, and an empty list says what to do. |
| 13 | Host → Sound | Four modes (All / All except… / Only… / Off), then a grid of raw exe names, then two lines of help. To keep Discord out you had to know to pick "All except…" and then find Discord in the grid. Nothing tied the sound to what you share. | Hick's Law; 5 Error prevention; 7 Flexibility | 3 | Sound is now up to five plain-language choices that fit what you share, each with a line saying what it means. The one that fits best is marked "Suggested":<br>• **Only *App*** when sharing a window: just that window's app.<br>• **Only apps on Screen *N*** when sharing one of several screens: the apps with a window on that screen that make sound (voice chats left out).<br>• **Everything except voice chat** when a known voice chat is running (Discord, TeamSpeak, Mumble, Zoom, Teams, Slack…).<br>• **Everything**, which warns "Includes Discord: friends will hear themselves." when a voice chat is running.<br>• **No sound**.<br>• **Choose apps…** opens the old picker as a fallback, with picked apps first and friendly names. |
| 14 | Host → Sound | When you change what you share, a sound choice made for the old window or screen would quietly stop fitting. | 1 Visibility; 4 Consistency | 2 | If you picked "Only *App*" or "Only apps on Screen *N*", the sound follows when you pick another window or screen. |
| 15 | Host → Choose apps | The list showed only apps that had already made sound, so a game that hadn't played anything yet couldn't be picked. The "♪ = playing now" help showed even when no app had the ♪. | 6 Recognition over recall; 8 Minimalist design | 1 | The list also shows apps with an open window. Order: picked, playing, made sound, then open windows. The ♪ help only shows when a ♪ does. |
| 16 | Host → Sound, first time | Someone hosting for the first time had to read the sound choices and pick one, though the right one was already marked "Suggested". | 7 Flexibility and efficiency; Hick's Law | 2 | Until a sound choice is saved or clicked, the suggested one is picked, and it changes with what is shared (a window, then a screen). Once the user clicks a choice, it stays. |
| 17 | Host → Everything except voice chat | Which apps counted as voice chat was a fixed list you couldn't see or change. A call in an app not on the list (a browser call, a new Discord client) wasn't caught, and a messenger you wanted friends to hear (say Telegram playing a video) was always left out. | 1 Visibility; 3 User control and freedom; 5 Error prevention | 2 | The list is bigger (Discord clients, gamer voice apps, meeting apps, messengers with calls). When this choice is picked, the voice chats found show under it as ticked chips ("✓ Discord"): untick one to let friends hear it. Apps recording the microphone right now also show, unticked, as "*App* · on the mic", so a call in an app not on the list can be ticked. Games with voice chat use the mic too, so the mic alone never leaves an app out. Choices are remembered (`host_voice_kept`, `host_voice_added`) when you go live. |

How the screen suggestion works: `win::window_monitor` (new, in `src/win.rs`)
asks Windows which screen each open window is on. That is matched against the
apps that have an audio session, and the screen's apps are sent as an "Only"
list. Apps opened on that screen after going live aren't in the list; picking
the suggestion again (or switching screens) refreshes it. On Linux the window
and "except voice chat" suggestions work where the app knows window app names
and per-app sound (PipeWire); the per-screen one is Windows only.

Left for later:
- Keep the "apps on this screen" list current while live, so apps opened later are included. Today it's fixed when you go live; doing this needs the host to update its capture list.
- Small previews of each screen and window, instead of the plain tiles and rows.

## Third pass: the proposals, done

These were the proposals P1–P9 of the earlier passes. Each row says what it was.

| # | Was | Where | Issue | Heuristic | Sev | Fix |
|---|-----|-------|-------|-----------|-----|-----|
| 18 | P1 | Host tab | At 1280×760 the Go live button was below the fold, under share, sound, camera and the drawer. | Hick's Law; 8 Minimalist design | 3 | Go live is pinned to the bottom of the window on the Host tab, in a bar that sums up the choices ("Sharing Screen 1 · Ctrl+Enter", "Sound: Only apps on Screen 1"). Errors about the choices show on that bar, next to the button. The choices themselves stay open above: they were already few after the second pass, and a summary that opens on click would hide the "Suggested" marks. |
| 19 | P2 | Nicks | Two nicks (watching and hosting) for what most people see as one. | 4 Consistency; Hick's Law | 2 | One "Your nick", in Settings and on the Host tab (the same field). Config: a new `nick`; when it's missing, the old `host_nick` is used (it owns the server claim in `host_tokens`), then `viewer_nick`. Saving writes all three, so an older version still works. The CLI (`shoulder host`, `shoulder watch`) uses the same nick. |
| 20 | P3 | Live screen | A fixed 500 + 48 + 480 px row: below ~1030 px wide the preview was cut off, and nothing scrolled. | 7 Flexibility | 2 | The two columns wrap: the preview goes under the status when the window is narrow, it keeps a 16:9 shape at any width, and the page scrolls. The buttons row wraps too. |
| 21 | P4 | Errors | Errors stayed up after the field was corrected, and showed above the button, away from their field. | 1 Visibility; 9 Recover from errors | 2 | Errors about a field (nick, password, server address) show right under it, with a red border, and go away as soon as its value changes. A wrong or missing stream password, found when connecting, goes under the Password field. Errors about the rest (sound, window, device) stay with their button. |
| 22 | P5 | Saved server | A saved address that didn't parse was dropped silently; Watch then asked for a server as if none had been set. | 9 Recover from errors | 1 | The address stays as typed. Settings shows why it can't be read under the field, and the Watch and Host server line says "can't be read". |
| 23 | P6 | Keyboard | Tab only cycled the text fields; chips, tabs and buttons couldn't be reached from the keyboard. | 7 Flexibility (accessibility) | 2 | Tab and Shift+Tab go through every field, tab, chip, row and button in reading order, with a ring on the one the keyboard is on (only when using the keyboard). Space or Enter presses it. Ctrl+1/2/3 (⌘ on macOS) open Watch, Host and Settings. |
| 24 | P7 | Watching volume | Ten bars 11 px wide, 24 px tall: hard to hit. | 7 Flexibility (Fitts's Law) | 1 | The bars are 14 × 32 px with no gap between them, so the whole control is one target, and dragging along it sets the volume. The scroll wheel and ↑/↓ still work. |
| 25 | P8 | Host: Enter | Enter in "Stream password" went live straight away. | 5 Error prevention | 1 | On the Host tab Enter moves to the next field. Ctrl+Enter (⌘ Enter), or the button, goes live, and the bar says so. |
| – | P9 | Sound hint | "♪ = playing now" was explained even with no ♪ shown. | 8 Minimalist design | 1 | Already done in fix 15. |

Checked in the app through devtools: the pinned bar at 1280 × 760 and at 520 × 600; Tab reaching Change and the share tiles, with the ring; Space picking Screen 2 and Enter opening Window; Enter in "Stream password" moving to the nick field; Ctrl+1 and Ctrl+3; the nick error under its field, cleared by typing; an unreadable saved address on Watch, in Settings, and still flagged after Esc; one nick ("ivens", from the old host nick) on Watch, Host and Settings; the bigger volume bars, by clicking one. The config change has a unit test.

Not checked:
- The live screen layout, since going live was out of bounds.
- Dragging along the volume (devtools clicks are a press and a release).
- The nick error on Go live: clicking Go live was blocked, though validation stops it before anything starts.

## Fourth pass: layout, and widgets that save clicks

| # | Where | Issue | Heuristic | Sev | Fix |
|---|-------|-------|-----------|-----|-----|
| 26 | Every tab | The logo and tabs moved when switching tabs: centred up and down on Watch, at the top on Host and Settings, and Host was wider (560 vs 460 px), so the tabs moved sideways under the mouse. | 4 Consistency | 2 | One page width (960 px) for every tab, and the header always at the top. |
| 27 | Every tab | Everything was one narrow column: wide windows were mostly empty and Host had to scroll. | 8 Aesthetic design; 7 Flexibility | 2 | Two columns that stack below about 712 px: Host has who you are, Share, Camera and Quality on the left and Sound on the right; Settings has a "You and the server" card (with Save) and a "This app" card (ffmpeg, version, logs, remove), so it's clear which sections wait for Save. |
| 28 | Watch | Nothing explained how to start (P10), and the right half was empty. | 10 Help and documentation | 1 | A "How it works" card in three steps beside the form. |
| 29 | Watch | The host's nick had to be typed again every time. | 7 Flexibility and efficiency; 6 Recognition over recall | 2 | "Recent": the last 5 hosts as chips under the nick field. One click watches; × forgets one. Config `recent_watched`, read from the old `last_watched` too. |
| 30 | Host → Sound | Every choice took two lines. | Hick's Law; 8 Minimalist design | 1 | Unpicked choices take one line, with the detail beside the title. The picked one keeps its detail on a line of its own. |
| 31 | Host → Camera | Five cameras made two rows of chips. | 8 Minimalist design | 1 | One line saying which camera (or Off), which opens into the list, with Refresh beside the heading. |
| 32 | Live | The host saw only a number, and a "joined" line for 8 s. | 1 Visibility of system status | 2 | "Watching": each friend's nick, lit up for a moment when they join, with an amber "slow connection" mark when the relay had to skip video for them (`Struggling`, new `HostEvent::Struggling`). "+N more" covers friends who were already there after a reconnect. |
| 33 | Text fields | The caret was dark blue on a dark field. | 1 Visibility | 1 | A light caret. |
| 34 | Password fields | There was no way to check what was typed. | 5 Error prevention | 1 | A Show / Hide button in masked fields that have text. |
| 35 | Host → Share | Screens and windows were plain boxes and text rows. | 6 Recognition over recall | 2 | Pictures of each screen in its tile, and of each window in its row (and in the Window tile once one is picked), taken again every 4 s while the Host tab shows. Windows only (`win::screen_thumb`, `win::window_thumb`). |

| 36 | Watching → Esc | A viewer who left stayed connected until the connection timed out (about 18 s): the host still counted them, and the relay, seeing them stop reading, reported them as struggling. Fix 32 made this show as "slow connection" on someone who had gone. | 1 Visibility of system status | 2 | Stopping a watch closes the connection, giving the close up to 150 ms to go out, so the host sees "*nick* left" at once (`src/viewer.rs`). |

Checked in the app through devtools: the three tabs at 1280 × 760 and at 600 × 760 (the columns stack), the camera list, Show / Hide, the screen and window pictures. Then live on this PC, with two copies of the app each using its own settings folder (`SHOULDER_DATA`), one hosting with no server and one watching 127.0.0.1: the Watching list with the viewer lit up on joining; the preview left out of it; "friend1 left" within 1.5 s of Esc after fix 36, where before it took 18 s and showed a false "slow connection" first; Recent ordering, one click on a chip watching, and × forgetting a host. The recent-host list also has a unit test.

Not checked:
- "slow connection" for a viewer whose network really is too slow (only the false alarm from fix 36 was seen).

## Fifth pass: the live screen

| # | Where | Issue | Heuristic | Sev | Fix |
|---|-------|-------|-----------|-----|-----|
| 37 | Live | The two columns were centred up and down separately, so the preview floated halfway down beside the status, and the page didn't line up with the other tabs. | 8 Aesthetic design; 4 Consistency | 2 | The live screen uses the page width (960 px) and the same cards as the tabs, top-aligned in two columns that stack when narrow. |
| 38 | Live | The state (live or paused), the controls and Stop were at the bottom, under a pile of faint lines. There was no way to see for how long you'd been live. | 1 Visibility of system status | 2 | A status bar at the top: a LIVE / PAUSED / CONNECTING badge, "You're live as *nick*", "Sharing Screen 1 · 12:34" (time since the server accepted), and Pause, Camera and Stop with their keys. Pause turns amber as Resume; Stop is red-tinted so it isn't mistaken for Pause. |
| 39 | Live | The nick showed twice ("You're live as ivens", then "ivens" again), and the link, the main way to invite, came last and was cut off. | 8 Minimalist design; Hick's Law | 1 | "Invite friends" leads with the link and a primary Copy link button; the nick, server and password follow, as "Or, in the app, they type". |
| 40 | Live | Warnings (paused, upload too slow, LAN only, no sound, camera error, capture restarted, lowered bitrate or codec) were grey or amber text lines mixed in with the settings. | 1 Visibility; 9 Recover from errors | 2 | They are banners under the status bar, amber for what needs the host and grey for information. |
| 41 | Live | Viewers were chips with no sense of when they came. | 1 Visibility | 1 | "Watching" is a list with a count: each friend's initial in a coloured circle, their nick, and "just joined" / "5 min", or "slow connection". An empty list says what to do. |
| 42 | Live | fps and Mbps were bare numbers; encoder, sound and camera were faint hints. | 1 Visibility; 6 Recognition over recall | 1 | A "Stream" card: fps and Mbps tiles, Mbps with a graph of the last ~50 readings, then Sharing, Video, Sound and Camera as labelled rows. |
| 43 | Live | A switched-off preview took a full 16:9 black box. | 8 Minimalist design | 1 | Switched off, it's a short box with a Show preview button; Hide sits in the card's title once it's on. The Stream card comes first. |

Checked in the app through devtools at 1280 × 760, live on this PC with a second copy watching: the status bar, the LAN-only banner, Copy link, a viewer joining, the graph filling, Pause (amber bar, banner, Resume) and the preview turned on.

Not checked: a narrow window (the columns stack through the same `columns` helper as the tabs), the camera button (no camera chosen), and the clock past an hour.

## Proposals (not done)

None open. P10 became fix 28.

## Files

- `src/ui/mod.rs`: fixes 1–25.
- `src/ui/text_input.rs`: `TextInput::set_text`, to put the saved values back (fix 1).
- `src/win.rs`: `window_monitor`, which screen a window is on (fix 13).
- `src/win.rs`: `mic_apps`, the apps recording the default microphone now; `session_pids` takes the device direction (fix 17).
- `src/audio.rs`: `mic_apps`, empty outside Windows (fix 17).
- `src/config.rs`: `host_voice_kept` and `host_voice_added` (fix 17).
- `src/ui/text_input.rs`: fields are Tab stops, and carry an error that clears when their value changes (fixes 21–23).
- `src/config.rs`: `nick`, `nick()` and `set_nick()`, reading the old `host_nick` / `viewer_nick` (fix 19); `src/host.rs` and `src/main.rs` use them.
- `src/ui/devtools.rs` and `tools/devtools-mcp`: no `h_nick` field any more; field errors show in the snapshot's `errors` (fix 21).
