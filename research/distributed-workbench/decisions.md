# Decisions

**Decided** means the owner's brief of 29 December 2026 says so. **Proposed** means it waits for
the owner's word. Each names what would reopen it.

| # | Decision | State | Why, and what was not chosen | Reopen when |
|---|---|---|---|---|
| 1 | **Bring your own connectivity.** The person supplies a reachable address; Kajo opens an authenticated session over it, by SSH or a local socket. | Decided. Replaces discovery over a public DHT, automatic router setup and the mesh in [remote-access.md](../../docs/remote-access.md) | An iPhone reached a Linux host through a VPN its owner already ran, so the missing part was Kajo and not the network. Not chosen: an own VPN, relay, NAT traversal, router setup, accounts. | Never as a side effect of another feature |
| 2 | **No central coordinator.** Hosts do not know each other; the client merges. | Decided; tested with four hosts | A hub is one more thing to run, to trust and to lose. | Something is needed while no client is open, such as push messages |
| 3 | **The host owns the execution**, one owner process for each terminal. | Decided; built | A crash takes one terminal. It costs about 3 MiB each; one server for all would cost less and lose more. | Someone needs hundreds on one host |
| 4 | **A terminal is host, terminal and incarnation.** A name only helps to find it. | Decided; built | Equal names on several hosts are normal (tested). | – |
| 5 | **The client's list is a set of observations**, each with its host and its age. No shared database, no sync between clients. | Proposed | Two clients may disagree for a moment, and each says when it last asked. | People need pins or notes on every device |
| 6 | **Synchronise the screen, not the bytes.** Next: a viewer on a slow link is brought to the newest screen instead of being dropped. | First half built; second half proposed | The useful half of Mosh without its UDP. History stays a separate, bounded question. | Loss on real networks shows that one stream is the limit |
| 7 | **Read `OSC 7501`, invent nothing.** With it the bell and the end of a process. Kajo's own publications stay as they are. | Proposed, while the draft moves | It is independent of Rex's software and says what is needed. Not chosen: an own protocol, or reading the screen. `OSC 9;4` maps to progress only if it proves common. | Its licence or next revision rules it out |
| 8 | **A report is not a result.** Observed, reported, published and decided stay four kinds. | Decided in the brief; partly built | A program that prints "tests passed" proves only that it printed it. | – |
| 9 | **One writer with a lease; no automatic resend.** The writer also sets the terminal's shape. | Decided; built, for the phone's shape in #256 | tmux mixes two people's typing into one line (tested earlier). | – |
| 10 | **Rights for each device**: watch, type, manage. | Proposed | Today a paired key may also stop and remove. | – |
| 11 | **Nothing restarts by itself.** After a loss Kajo says "unknown". Starting again is a new execution, by explicit choice. | Decided | Rex starts trusted programs again. That is useful for an editor and wrong for a deployment. | The owner wants resume; then each program opts in |
| 12 | **An ordinary shell stays local and ends with its window.** A lasting one is chosen. | Decided; built | Local use needs no host, no setup and no extra memory. | Measured use shows people regret it |
| 13 | **No predicted typing now.** | Proposed | The phone writes a line locally. Inside full-screen programs a guess can show a screen that never was. | Typing from a desktop over 100 ms or more proves poor |
