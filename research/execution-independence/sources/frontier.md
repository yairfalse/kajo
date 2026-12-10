# Frontier source record and reproduction

Collected **10 December 2026**. Source code was read in isolated shallow clones, not added to Kajo or adopted as dependencies. See [engines](../studies/engines.md), [rendering](../studies/rendering.md) and [Rex and comparables](../studies/rex-and-frontier.md) for per-claim source links. Source-level observations alone do not measure resource use, certify security, or prove feature parity.

| Source | Exact revision | Interpretation |
|---|---|---|
| [ghostty-org/ghostty](https://github.com/ghostty-org/ghostty/tree/2f1c682bc2443198540ddf5eca5e863b65489fb5) | `2f1c682bc2443198540ddf5eca5e863b65489fb5` | Head; VT C headers 1.0.3, not a runtime version attestation. |
| [ghostty-org/ghostling](https://github.com/ghostty-org/ghostling/tree/63842bf8e5e481160f81d348da9ff6fd27986798) | `63842bf8e5e481160f81d348da9ff6fd27986798` | Head; sample client only, not Ghostty app or package. |
| [wezterm/wezterm](https://github.com/wezterm/wezterm/tree/01821526971234923bc13a67bb3296556b56260f) | `01821526971234923bc13a67bb3296556b56260f` | Head; wezterm-term 0.1.0 in workspace, mux codec 46. |
| [alacritty/alacritty](https://github.com/alacritty/alacritty/tree/966f93a352aefc06ab26de9f34a5e85ab0e77a8a) | `966f93a352aefc06ab26de9f34a5e85ab0e77a8a` | Head; alacritty_terminal 0.26.1-dev, manifest MSRV 1.85. |
| [migueldeicaza/SwiftTerm](https://github.com/migueldeicaza/SwiftTerm/tree/1ca6a8261bd59aae1fefafaa8c7129b4add746da) | `1ca6a8261bd59aae1fefafaa8c7129b4add746da` | Head; SwiftTerm 2 API and current example docs. |
| [migueldeicaza/SwiftTerm](https://github.com/migueldeicaza/SwiftTerm/tree/b30669619244453a66b14a6b10ec859e3016d6fd) | `b30669619244453a66b14a6b10ec859e3016d6fd` | Exact Kajo dependency; render-only macOS view confirmed at this revision. |
| [GNOME/vte](https://github.com/GNOME/vte/tree/0c24865e363299e9773c944f8a528fbe196e4798) | `0c24865e363299e9773c944f8a528fbe196e4798` | Head; Meson 0.85.0. Do not confuse with Linux VM 0.76.0. |
| [kovidgoyal/kitty](https://github.com/kovidgoyal/kitty/tree/b1e13cb6bb214a3290f31d1aff86bdbea2d2c7e9) | `b1e13cb6bb214a3290f31d1aff86bdbea2d2c7e9` | Head; full terminal and protocol documents, not a portable library API. |
| [nivox/rex-attach](https://github.com/nivox/rex-attach/tree/0923e8d10e0f04271ea7df3735f29c52488900c6) | `0923e8d10e0f04271ea7df3735f29c52488900c6` | Head; independent open client, not Superlogical server or macOS app. |
| [yairfalse/kajo](https://github.com/yairfalse/kajo/tree/5d926a74fb9ed87b497c785eb27ce121b491a312) | `5d926a74fb9ed87b497c785eb27ce121b491a312` | Kajo audited default branch; identical tree to v0.2.0 noted in prior assessment. |
| [migueldeicaza/pane](https://github.com/migueldeicaza/pane/tree/db2768fab2dd593f5ce0b71c98f77aabe268f394) | `db2768fab2dd593f5ce0b71c98f77aabe268f394` | Compact SwiftTerm-based mux; binary protocol, last commit Jan 2026. Not certified as a deployable dependency. |

**libvterm** — [author's release index](https://www.leonerd.org.uk/code/libvterm/) and [0.3.3 tarball](https://www.leonerd.org.uk/code/libvterm/libvterm-0.3.3.tar.gz). Downloaded SHA-256: `09156f43dd2128bd347cbeebe50d9a571d32c64e0cf18d211197946aff7226e0`. The [Neovim libvterm fork](https://github.com/neovim/libvterm/blob/934bc2f/README.md) says Neovim now bundles its version; it is not authoritative for the standalone 0.3.3 tarball.

**Changes and discussion informing the choice:**
- [Ghostty VT 1.0 preparation / PR #15126](https://github.com/ghostty-org/ghostty/pull/15126), [stability contract](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/dist/doxygen/pages/stability.md). Published C ABI maturity improved; *not* an endorsement of a durable snapshot format.
- [WezTerm remote alt-screen mouse fix](https://github.com/wezterm/wezterm/commit/e7280b8c8867d1bf307cfce71c260b8702a8b4d0): metadata controls input even when cells look correct.
- [Alacritty bounded zero-width storage](https://github.com/alacritty/alacritty/commit/ede2ac144da4dec4c075bfa803aacf3b3739bce6): finite retention influences semantic fidelity. Our independent fixture below tests the implication.
- [VTE GTK4 accessibility range correction](https://github.com/GNOME/vte/commit/39dc6648b29eaf17df52333340416a1d6dce00a0): presentation includes externally queryable semantic text.
- [rex-attach outer Kitty keyboard synchronization](https://github.com/nivox/rex-attach/commit/0923e8d10e0f04271ea7df3735f29c52488900c6) and [Ghostling documented key-event limit and upstream GLFW discussion](https://github.com/glfw/glfw/issues/1502): a correct parser does not supply missing native key events.
- [SwiftTerm render-only frame API at the exact pinned revision](https://github.com/migueldeicaza/SwiftTerm/blob/b30669619244453a66b14a6b10ec859e3016d6fd/Sources/SwiftTerm/Documentation.docc/ExternalRendering.md), distinct from the separate portable headless API at HEAD.

**Vendor source provenance.** Rex documentation is live and not pinned like a Git tree. Below are the SHA-256 values for the **extracted text**, not the original web assets, on this date. Reproduce with `curl -fsS URL -o page.html`, `pandoc --wrap=none -f html -t plain page.html -o page.txt` (pandoc 3.14), then `shasum -a 256 page.txt`. Changing site chrome may change the digest without changing the protocol. No private server or traffic was used.

| Page | Plain-text digest |
|---|---|
| [Architecture](https://www.superlogical.com/rex/docs/what-is-rex) | d3a8a28c3b158d891fc21244083a7e08f4bb97dae6ceceb8ade8b904ab66d82f |
| [API](https://www.superlogical.com/rex/docs/reference/api) | b83a5808e8ea464f190ad10d3233ac6e63ad501eaa3737eadec212fa3f923656 |
| [Program status](https://www.superlogical.com/rex/docs/build/program-status) | fb41fb6d7acf67bd55282d92d905129f44876c06e488e2b76acf524a8184121a |
| [Program resume](https://www.superlogical.com/rex/docs/build/program-resume) | 7c1bb76dd81f785ea6273ceb16d0d648e7eebdaa83dc5c1ee722219570fd8253 |
| [Session restore](https://www.superlogical.com/rex/docs/features/session-restore) | a1033966daf72ce16b7bc3d931ba34b53c51ab0d91eca2e057c8c3612c812ce5 |
| [Remote access](https://www.superlogical.com/rex/docs/linux/remote-access) | 34a59eedffe5ba999254d3280da590deb499112e6db7360210ac65cc671d1800 |
| [Shared server](https://www.superlogical.com/rex/docs/linux/shared-server) | 4933e87baf87a22fd0b56389d3816c3566ea11dc8be7ba6106b9a00f269647b0 |
| [Device policy](https://www.superlogical.com/rex/docs/server/device-policy) | b53f83e485f1ff4ba146af5fbbab019e8d4344a78ef5c4ffb863b2b32dacd7ba |

## Independent local checks: results and limits

macOS 27.2.1, arm64, Apple clang 21.0.0, cargo/rustc 1.89.0. Both libraries were built from the pinned sources in a temporary research directory. **Measured:** all 43 official libvterm 0.3.3 fixture files completed on the second run; its initial upstream harness tried loading an uninstalled /usr/local/lib dylib. The fix statically linked the *same* harness/library, without substituting a different engine or installing anything globally. [Raw log including first failure](frontier-libvterm-tests.log). **Measured:** Alacritty reference harness: 45 passed, zero failed, including Vim, tmux, wide/zero-width, history/reflow, and vttest movement fixtures. First sandboxed attempt could not write the upstream Git dependency cache; authorized retry ran the locked test unchanged. [Raw log](frontier-alacritty-tests.log). Neither count is a score: different fixture sets and defaults. The 0.60 s Alacritty harness time is **not** comparative parser throughput.

**Same-corpus experiment.** The [Rust probe](frontier-corpus.rs) calls Alacritty's headless term and libvterm's C ABI in the same process, 24 × 4 UTF-8 cells. It compares each engine against itself under whole-buffer vs one-byte chunks and checks the exported Unicode scalars at row 0 column 0 after each independent input. It tests the primary cell after leaving alternate screen; it does not claim full-screen equality. [Raw output](frontier-corpus.log):

| Fixture | Alacritty | libvterm |
|---|---|---|
| ASCII A, then separately a primary A / alternate X / return fixture | Both cases retained U+0041 | Same |
| Single precomposed é with possible mid-UTF-8 split | U+00E9 | Same |
| A + 12 identical U+0301 combining marks | Base + **9** marks | Base + **5** marks |

All four whole/byte-at-a-time pairs agreed **within** each engine. Difference **between** engines is externally observable from their cell APIs even though both upstream suites passed. This is a bounded observation; it does not say one engine is “Unicode correct” or that any particular UI rendered a different pixel. It motivates a cross-engine copy/search/serialization oracle and testing more than screenshots.

### Reproduction (isolated Unix directory)

Use the paths below in an empty directory, with the supplied Rust probe copied there. The approved rerun on the Mac had network access for the exact upstream lockfile and ordinary Cargo caches; it does not install dependencies into Kajo.

```sh
curl -fsS https://www.leonerd.org.uk/code/libvterm/libvterm-0.3.3.tar.gz -o libvterm-0.3.3.tar.gz
printf '%s  %s\n' 09156f43dd2128bd347cbeebe50d9a571d32c64e0cf18d211197946aff7226e0 libvterm-0.3.3.tar.gz | shasum -a 256 -c -
tar -xzf libvterm-0.3.3.tar.gz
(cd libvterm-0.3.3 && make libvterm.la t/harness && cc -Iinclude t/harness.c .libs/libvterm.a -o t/.libs/harness && make test)
git clone https://github.com/alacritty/alacritty.git
git -C alacritty checkout --detach 966f93a352aefc06ab26de9f34a5e85ab0e77a8a
export CARGO_TARGET_DIR="$PWD/alacritty-build"
(cd alacritty && cargo test --locked -p alacritty_terminal --test ref)
mkdir -p static
cp libvterm-0.3.3/.libs/libvterm.a static/
rustc --edition=2021 frontier-corpus.rs -L dependency=alacritty-build/debug/deps -L native=static \
  --extern alacritty_terminal="$(find alacritty-build/debug/deps -name 'libalacritty_terminal-*.rlib' -print -quit)" -o frontier-corpus
./frontier-corpus
```

The static-only search directory prevents Darwin using a similarly named dynamic library with an uninstalled install name. An empty build directory avoids accidentally selecting an rlib from a different configuration. No host bridge, shared kernel, GPU renderer, network or real agent was measured by this probe.
