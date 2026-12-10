# Checking a build from iPhone

Open [the interactive walkthrough](index.html) in a browser. It is a single offline file. On a narrow screen it shows just the phone UI; on a larger screen it includes a short guide. All machines, output and times are examples. No keystrokes leave the page.

[See all three screens together](preview.png).

**Try this:** Tap **Kajo build**. Did the tests pass? Now tap **Take control**, tap **Run sample: pwd**, and **Release control**. The output stays on screen after release. Returning to the list starts the sample journey over. Try **Dev server** for a terminal someone else controls, or **Release check** for a host you cannot reach.

## What should feel easy

| From the user's point of view | Proposed behavior |
|---|---|
| “Is my build finished?” | Open the named terminal in one tap. Show actual terminal output, even if all it says is that work is still underway. Do not guess build status from the shell's existence. A separate host heading disambiguates identical names. |
| “I need to type.” | One **Take control** action when the writer slot is available. Only after a host acknowledgement may input be enabled or the PTY resized. In a real client, bring up the native keyboard then, with Esc, Tab, Ctrl and arrows in its accessory row. Taking control does not type anything. The walkthrough exercises one fixed command, not a live keyboard or arbitrary command entry. |
| “Someone else is using this.” | Keep watching at the existing size; allow local scrolling/panning. Do not steal control. Offer the name of the controlling device **only if known**; otherwise say “Another device has control.” |
| “I'm putting my phone away.” | Back, backgrounding, locking the phone or losing the connection ends phone control without ending execution. Release promptly when possible; the host lease expires if the client disappears. Return in read-only mode. Never send a queued key again on an uncertain connection. |
| “Don't let my Mac fall asleep during this.” | Host power is separate from attachment. From either the read-only or typing view, a user authorized to manage that host can explicitly request 30 minutes; show the host-confirmed end time and a cancellation control. Leaving the view does not cancel it. “Until the command finishes” belongs at launch of a known command, not on an arbitrary prompt. Neither option guarantees operation with the lid closed. |
| “Where did my terminal go?” | Retain the name and last contact if the host is unavailable. Report “Host unreachable”; never imply exit, start a replacement job, or show stale output as live. |

## Scope of this design

The happy path assumes a previously authorized, reachable host. First-use onboarding should have one **Add host** action, remember its friendly name, and use existing SSH authorization. It should not turn on Remote Login, ask for a Kajo cloud account, or require pasting a terminal handle. This study does not implement onboarding, SSH, a shell, an iOS app, or a power assertion.

The [v0 host contract](../contract.md) already has fenced execution handles, one input/resize lease, and independent attachments. The phone would need an interactive attachment initially without a lease (not a permanently observer-only capability) or a fresh authorized connection for explicit acquisition. Friendly controller names and confirmed host power state need explicit host data; they cannot be inferred from terminal bytes. A real client must recheck authority on every foreground/reconnect; navigating browser history in this offline study only selects a mock screen.

Borrow the [Rex mobile session model](https://www.superlogical.com/rex) and [discoverable terminal keys](https://www.superlogical.com/rex/docs/reference/ios-settings). Defer multi-pane layouts, remote clipboard synchronization and push notifications. None helps answer the first question faster.

## Review on an actual iPhone

Give someone the open prototype without explaining its controls. Ask them to check the build, enter the sample command, put the keyboard down, and tell you what happens to the build. Then ask whether the Linux job has exited and how they would keep the Mac awake for half an hour.

The design succeeds if they find the result in one tap, can tell who may type, do not mistake “unreachable” for “stopped,” and can see and cancel the keep-awake expiry. Note hesitation or accidental actions rather than coaching. Before building a native client, also test real software-keyboard occlusion, Dynamic Type, VoiceOver focus, and reconnection from a different network. Browser layout checks are not evidence for those.
