# Kajo in your pocket

**Proposed companion design.** Keep the Kajo workspace, Return, and independently owned terminal. Give the phone one useful trick: move between **what happened**, **the live terminal it happened in**, and **what you want to say next**, without losing the worktree or taking someone else's keyboard.

[View the three screens](mobile-companion.png) · [scalable version](mobile-companion.svg). The storyboard uses fictional data. It extends the [execution and attachment design](salomoniko.md), not the shipping app or its wire contract.

## One walk, three screens

1. **Return.** Open a previously authorized workspace. Outstanding explicit attention comes first when present; otherwise show selected results with source and time. The example shows “48 tests passed” because a test runner *published that result*. A newer run might already be under way. Tap **Open terminal** to inspect its source. With no publications, show “No saved results” and the named terminals; never require an agent. With no trusted host yet, show **Add host** instead of a fabricated workspace. Verify host identity before showing live data.
2. **Terminal.** Show the host's current screen immediately after synchronization, labeled **Live · Read only**. The first phone walkthrough exposed a specific problem: the user felt they had to tap *Take control* to find the test result. In this design, reading has no prerequisite, and the only prominent action is the command line under the terminal. A tap on it, or on the terminal, brings the keyboard and asks for control at once. This document first had a **Write a follow-up** button that opened a local draft without a lease; then a refusal came only after a line had been written, and the terminal could not take the phone's shape before it. While another device has control the draft can still be written, and stays on the phone. While the phone only watches, the host's columns stay as they are: a wider terminal is panned, a double tap shows all of them at once and a second one goes back, and turning the phone changes nothing on the host. While the phone has control, the terminal takes the phone's own columns and rows, as it takes a desktop's. This document first said that the phone never resizes; a program drawn for a desktop's columns was then either cut off or very small, and the owner found it too small to use (29 December 2026). The shape stays until another device takes control and sets its own, so a desktop that watches meanwhile sees the phone's. The person sets how large the type is, from 8 to 20 points, with **A−** and **A+** or with two fingers, once for every terminal, and the phone remembers it. The two keys stand beside the command line, and among the other keys while the person writes. Until it is set it is 16 points and follows the text size of the phone, up to 20; it was 12 for a day, smaller than the fixed 14 before it, and the owner found that too small (31 December 2026). While the phone has control, larger type means fewer columns and rows for the program. The keys a phone keyboard lacks (Esc, Tab, Shift-Tab, Ctrl-C, arrows) come with the keyboard and need the same control.
3. **Draft.** Show the destination above the native text field, not buried in a confirmation. Dictation is the keyboard's own or the composer's **Mic** button (the owner's choice after trying the phone app, 16 December 2026). Speech is recognized on the phone only and is refused where the phone cannot do that; Kajo keeps no recording and uses no transcription service. Stopping dictation, navigating back, or unlocking the device never sends. **Send to agent** is shown only for a program that explicitly offers an independently framed follow-up operation. Bind that operation to the execution incarnation and the current program input target; refuse on target change. The storyboard assumes that capability, which v0 does not supply. An exclusive writer lease does not clear a half-written shell command. On an ordinary shell the live line is shown above the draft, and Return, on the keyboard or beside the draft, runs the line. This document first said that Return in the editor never sends and that text and Return are two taps; the owner tried that on a phone and could not enter a command (29 December 2026). Still never paste the draft plus Return into a PTY as one write: they are two submissions, and Return goes only after the host's receipt says that all of the text was written, while this phone still has control. After any other receipt the app shows what happened and presses nothing. **Type** writes the draft without Return, Tab writes it and then asks the shell to complete it, and on an empty draft Return, Tab and Backspace go to the terminal alone. Default to one line; if a draft contains line breaks, which only a paste or dictation can put there, explain and ask the user to edit rather than silently splitting it into commands. Check the host grant and any required writer lease at submission; the phone app keeps a lease it was granted while it is open, and gives it back when it is closed or the phone is locked (the owner's decision, 16 December 2026). Do not guess whether an agent is ready.

The desktop command palette, a touch action and a hardware keyboard can invoke the same named actions. No swipe, long press, microphone or haptic is required. A person returning to the desktop finds the original worktree and execution; their **unsent phone draft is not silently synced**.

## Simulator implementation

The watch screen admits actions to one serial writer per attachment. A
stalled writer cannot accumulate keystrokes or drafts: behind a key it takes one
line, and nothing after that. Release and a later
control request can be ordered behind a pending grant (three actions at
most). A second release that would exceed this bound closes the attachment
and discards the queued reacquire. Leaving retires the writer and closes its route separately. Release
during a blocked text or key write also retires the route; reconnect starts
as an observer and never inherits an action.

A network can go silent without an error. The app asks the host for a sign of life after
every five seconds without one, and gives the connection up after 15. Back in front, or on
another network, it asks at once and waits three seconds. What still arrives counts as a
sign of life, so a slow connection is not cut for being slow.

When the host's helper ends without an answer, the app repeats what the host said about it.
A lost connection is tried again by itself. Where that would change nothing (another host
key than the pinned one, a refused key, no Kajo there) the app stops, says why, and tries
again when the person asks for it or comes back to the app. The pinned key stays pinned.

A long press on a terminal, "copy" among the keys, or the button under an ended one opens
the text of the screen as it is at that moment: rows that run on are one line, the word that
was pressed is selected, and one tap copies it, or all of it. Opening it lets go of control
and of what waits for it, as leaving the terminal does; the draft stays. The text of a
screen that is not live says so. Only a web address that is written out can be tapped, and
it opens in the browser. The rows above the screen that were read are in it too.

Above a shell's screen are the rows its host keeps, and the same finger, keys and VoiceOver
actions go there. That is reading: it needs no control and changes nothing for others. The
host tells their number with each screen, and the app reads those in view in pages, each
overlapping what it has, since an answer is valid for one state of the terminal only: where
the overlap differs, what was read is forgotten, never joined. A row still on its way is a
dot, never an empty line; while a program prints without a pause, dots can stay. Output
does not move the rows being read, and typing goes back to the screen. They are text
without colours. Without a connection, what is
being read stays.

A host keeps 512 KiB of them, often fewer than a thousand rows, or as many lines as the
shell was started with: a lasting tab takes the number from Kajo's settings, up to 60,000.
It drops hundreds of the oldest at once. When the app sees fewer rows, it goes back to the screen, as it cannot tell
where those being read are now. As many rows can still be others, so what was read is kept
only while it is being read: back at the screen it is forgotten, and scrolling up reads
again. Within one reading, each page after new output overlaps the known rows by half, and
rows that are all alike prove nothing (`client-core/src/earlier.rs`). The text page puts
them before the screen only where they were found to fit to it.

A program that fills the screen or follows the mouse, as Claude Code and `less` do, scrolls
by itself, and the host keeps no rows of it. Over one, a finger that goes up or down turns
the program's wheel, as a desktop's mouse does, and so do "pg↑" and "pg↓" beside the line,
among the keys and in VoiceOver. That is typing: it asks for control once for each touch,
as a tap does, but opens no keyboard, and while another device has control it moves
nothing. Rows that cannot be sent at once are owed: they go together, turning back takes
them back, and a lost connection forgets them. The host makes each row a wheel event or an
arrow key, whichever the program wants when it arrives: over a shell, or once the program
has ended, it refuses, since an arrow would bring back an old command. An older helper
refuses it for programs that do not follow the mouse, such as `less`, and the app says that
the program did not take it.

A terminal whose Kajo stopped without ending it, as when its machine starts again, cannot be
opened any more. Its machine knows: the socket is there and refuses, and the lock that the
owner holds for its whole life is free. It says so beside the state, which stays "unknown",
since a program can outlive its terminal. The app then shows it as gone, says why once, and
does not try again; the page of all work counts it and neither offers nor swipes to it. An
older helper does not say this, and the app tries again as before.

The reader checks ten-second waits for the initial live or ended screen,
control, a write and a receipt. Unrelated output does not extend them.
Before a grant, a draft is local. Once submitted, a missing outcome is
uncertain, never a reason to resend. A draft cancelled while still queued
has not been submitted and is reported as refused. A writer can also reject
a claimed draft before admission. Every admitted draft has a receipt,
even for uncertain delivery, before the binding reports disconnection.
Only that event proves the queue drained, not a local display failure.
Cancellation stops transport but keeps unread receipts until close. Even
after a display failure the reader drains those receipts before disconnect.
For descriptor attachments the binding waits on a cancellation pipe alongside
both directions of I/O. It requires exclusive ownership of the socket or pipe
ends because it enables nonblocking I/O. SSH uses its own hang-up path.
Adjacent updates of the same screen
status can replace one pending UI refresh, not a receipt or role change.
Paint timings are collected only by the self-test. The simulator journey
also checks 44-point key targets with the editor open. This is not a
physical handoff, dictation or accessibility acceptance run.

### All work on one page

The app's first page lists the work that is open on every saved machine, in any
terminal there: what it is for where somebody said so, the program, the folder and
for how long. It asks all machines at the same time and shows each answer as it
comes, so one that is out of reach does not hold up the others. There is no
hub: the phone puts the lists together itself.

- Work in one of Kajo's lasting terminals opens with a tap, and comes first; under it
  stands the terminal's own name. Work in any other window comes after it, under **In
  windows there**: the phone can say that it is there, but only that window shows it. A lasting terminal in which nothing runs is marked **prompt** and is not counted
  as running. Two pieces of work in one terminal have a line each, and both open it.
- Of what can be opened, the newest work comes first, then the terminals at their prompt. What work opened
  for itself, such as an editor's shell, is named with it and has no line of its own.
- A machine with an older Kajo lists its lasting terminals only, and the page says so.
  It is never shown as having nothing open.
- A terminal without work is marked **prompt** only where the machine's list is whole.
  Otherwise it is marked **open**: its work may be what is missing.
- Remarks of Toimija, such as two sessions in one folder, are not shown here. They are
  for whoever sits at that machine: `kajo work` there tells how many there are.

- A machine is called what it calls itself. Where it does not say, or two are called the
  same, it is named by its address, which its own page always shows.
- In sight, the page asks again every 15 seconds and says nothing of it: what it shows
  stays until the answer is there. Pulling it down asks at once. "Ask again" is there
  while a machine is silent, and always with VoiceOver, for which the page does not ask by
  itself: drawn anew, it would lose the reader's place.
- A machine that does not answer keeps its last list, in grey, with the time it
  was last seen and the reason. Its terminals show no state, because nobody can
  say. Only its own machine says that a terminal is gone: by name, and then that stays, for
  every address of that machine and whatever list comes later, or by a new and whole list
  without it.
- The last lists (names, folders and projects of terminals, and of work its
  purpose, program, folder and start; never contents or a program's arguments) stay in the app's settings beside the list of machines, not in the
  Keychain. Forgetting a machine removes its list, and a machine that comes back
  with another key starts without one.
- Two logins on one address are named with their login. A machine whose saved keys
  disagree is not asked, but it is counted and named.
- A swipe over the bar goes to the next terminal, on any machine that answered.
  A machine saved under two addresses is gone through once; its pinned key says
  that it is one machine. From a machine's own page, a swipe stays on that machine.
  It is optional: the way back and the page lead there too, and VoiceOver has
  both directions as actions. Leaving a terminal this way gives control back,
  the next one opens read-only, and a draft is never left behind.

The simulator check runs two SSH hosts whose terminals have the same names, one of
them saved under two addresses. Each runs a program that the other can only show as
work in a window. It takes one host out of reach and brings it back, and
then goes through all four terminals, each once. It does not cover a real phone or a slow network.

## Portable behavior, native interaction

The reusable unit is a **session with explicit actions and outcomes**, not a screen class. Do not put iOS types in the client API or choose a cross-platform renderer just for visual parity.

| Owner | Share once | Platform-specific edge |
|---|---|---|
| Host | Fenced execution identity, PTY state and widths, bounded history, grants and exclusive lease. Return records remain with their publisher/store. | An authenticated adapter must actually expose permitted Return records and their source association. v0 does not automatically sync Return to a phone. Without that capability, show terminals; no invented results. |
| Portable client | Accept intents to observe, compose, send, release and reconnect. Emit named connection, authority, draft and delivery states. Keep secrets out of display state. Keep presentation independent of SSH/QUIC selection. | Give the platform a cancellation boundary and owned view data, not file descriptors, raw owner capabilities, or callbacks into a destroyed screen. Ignore results from a superseded attachment generation. |
| Native shell | Same information hierarchy, command names, keyboard-free read path and semantics for Back, lock and Send. | iPhone: navigation stack, native editor, keyboard dictation and the Mic button, VoiceOver, Keychain. Android: system Back, native editor/IME, TalkBack and Keystore-backed credentials. System dictation availability/privacy follows the keyboard; typing always works. |
| Local persistence | Bind drafts to authenticated host, workspace and execution incarnation. Isolate an uncertain submission from an editable unsent draft. Do not place text or credentials in telemetry, notifications or URLs. | Use protected app storage, an explicit discard action and the platform lifecycle. If secure draft storage is unavailable, keep it in memory and say it won't survive closing the app. No silent clipboard or cloud fallback. |

**A concrete port test:** on iPhone the composer may push onto the navigation stack; on a wide Android tablet, Return can stay in a left pane while the composer opens at right. Both must emit the identical sequence: open source → observe → edit locally → explicit send. Back closes the composer without stopping the process; rotating, switching panes or showing the keyboard never writes input, and changes the host's geometry only while this device has control. This is the boundary worth sharing—not a pixel-perfect copy.

## States users can trust

| Situation | Visible response and permitted action |
|---|---|
| No network before Send | “Offline · Draft not sent.” Keep editing; do not queue it for automatic delivery. |
| Desktop holds the writer | “Another device has control. Your draft was not sent.” Keep the draft; never retry on release. Beside that line stands **Take over**: only a tap on it takes control from the other device, and it sends nothing that was refused before. When the other device takes it back, the page says so and offers the same again. This document first said never to steal; the owner wants to go on at the phone with work that is still open at the desk (29 December 2026). |
| Target accepts framed follow-up | “Submitted to agent.” Not “Agent acted on it.” For ordinary live typing, a PTY acknowledgement means only that the terminal accepted bytes. If the connection drops after submission but before confirmation, show “May have been sent”; reconnect to observe, never replay. |
| Terminal ended, was replaced, or source link is absent | Keep the retained result readable. Disable sending to the old execution; choosing another target is deliberate. An unreachable host is not an exited shell. |
| App locks mid-edit | Release authority where possible; the host lease expires otherwise. While the app is open it keeps the control it was granted, and gives it back when it is closed or the phone is locked (the owner's decision, 16 December 2026). A system question over the app, or Control Center, is not leaving. Foreground starts observing with a fresh snapshot. Keep unsent text distinct from anything possibly delivered. |

## Design acceptance, before a framework decision

- Give someone a phone and ask whether the latest *saved run* passed. They must find the result and its source without taking control. Repeat with an ordinary shell and no published result: they should find output, not a guessed completion badge.
- Start a draft on an iPhone, interrupt dictation, lock/unlock, then send deliberately. Repeat the same script on Android with dictation disabled and a physical keyboard. Compare target identity, visible outcome and host input count, not screenshots.
- On a narrow phone with large text, keep the destination, editable words and Send reachable above the keyboard. Keep at least 44 pt targets on iOS and 48 dp on Android. VoiceOver/TalkBack should announce source, connection and submission outcome, not read every terminal redraw.
- Test reconnect on cellular with an independently powered host; rotate and change text size while the desktop watches. No PTY resize without control, lost draft, duplicate submission or unexpected control transfer. Physical results are **not yet measured**.

Keep the first build small: Return when available, a read-only terminal, a local composer and truthful send receipts. No new cloud account, phone-side shell, mandatory relay, automatic restart or custom voice pipeline.
