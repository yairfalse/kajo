.PHONY: build cli run install package source test test-core test-desktop test-terminal typecheck-swift ghostty-probe-typecheck ghostty-probe
.DELETE_ON_ERROR:
.DEFAULT_GOAL := build

# The published experiments are independent crates, not desktop dependencies.
.PHONY: research-test
research-test:
	$(CARGO) test --locked --all-targets --manifest-path research/execution-independence/experiments/owner-lab/Cargo.toml
	$(CARGO) test --locked --all-targets --manifest-path research/native-execution/lab/resources/Cargo.toml
	$(CARGO) test --locked --all-targets --manifest-path research/remote-transport/lab/Cargo.toml
	mkdir -p .build/research
	rustc --edition 2024 --test research/execution-independence/experiments/mux-lab/main.rs -o .build/research/mux-oracle
	.build/research/mux-oracle
	# drive.rs is pinned byte for byte by a recorded digest (results/remote/final/mac-sha256.txt):
	# reformatting it would detach that evidence, so it is parsed but not format-checked.
	git ls-files -z -- 'research/**/*.rs' ':!research/native-execution/lab/remote/drive.rs' | xargs -0 rustfmt --edition 2024 --config skip_children=true --check
	rustfmt --edition 2024 --config skip_children=true --emit stdout research/native-execution/lab/remote/drive.rs > /dev/null

# Only builds that explicitly use the shared engine need the pinned library.
.PHONY: persistent persistent-test client-app client-core-check client-core-words client-core-deps client-core-symbols
ifneq ($(wildcard $(CURDIR)/.build/persistent-vt/libghostty-vt.*),)
KAJO_VT_LIB_DIR ?= $(CURDIR)/.build/persistent-vt
export KAJO_VT_LIB_DIR
endif
persistent: cli
	@test -n "$(KAJO_VT_LIB_DIR)" || { echo 'Set KAJO_VT_LIB_DIR to the pinned libghostty-vt directory (see docs/persistent-v0). On a Mac, KAJO_ENGINE=swiftterm builds without it.' >&2; exit 2; }
	$(CARGO) build --locked --release --manifest-path Experiments/PersistentTerminal/Cargo.toml
	install -m 755 "$(CARGO_TARGET_DIR)/release/kajo-host" .build/kajo-host

.PHONY: check-gtk-pane
GTK_PANE = Experiments/PersistentTerminal/gtk-pane/Cargo.toml
ifeq ($(shell uname -s),Linux)
GTK_PREVIEW := $(shell pkg-config --exists 'gtk4-wayland >= 4.18' wayland-client && echo yes)
endif
check-gtk-pane:
	$(CARGO) fmt --check --manifest-path $(GTK_PANE)
ifeq ($(shell uname -s),Linux)
	$(CARGO) clippy --locked --manifest-path $(GTK_PANE) --all-targets -- -D warnings
ifeq ($(GTK_PREVIEW),yes)
	$(CARGO) clippy --locked --manifest-path $(GTK_PANE) --features wayland-preview --all-targets -- -D warnings
endif

.PHONY: test-gtk-pane
test-gtk-pane: check-gtk-pane
	@test -n "$(KAJO_VT_LIB_DIR)" || { echo 'Set KAJO_VT_LIB_DIR to the pinned library directory.' >&2; exit 2; }
	$(CARGO) build --locked --manifest-path $(GTK_PANE)
	$(CARGO) test --locked --manifest-path $(GTK_PANE)
ifeq ($(GTK_PREVIEW),yes)
	$(CARGO) test --locked --manifest-path $(GTK_PANE) --features wayland-preview
endif

persistent-test: test-gtk-pane
endif

# On macOS the live gate also runs the small Mac app's self-test, so it builds it first.
ifeq ($(shell uname -s),Darwin)
persistent-test: client-app check-gtk-pane
endif
persistent-test:
	@test -n "$(KAJO_VT_LIB_DIR)" || { echo 'Provision .build/persistent-vt with the verified engine before running the live gate.' >&2; exit 2; }
	$(CARGO) fmt --check --all --manifest-path Experiments/PersistentTerminal/Cargo.toml
	rustfmt --edition 2024 --check Experiments/PersistentTerminal/src/engine.rs Experiments/PersistentTerminal/validation/*.rs
	$(CARGO) clippy --locked --workspace --all-targets --manifest-path Experiments/PersistentTerminal/Cargo.toml -- -D warnings
	$(CARGO) build --locked --bin kajo
	KPT_PROVE_PROJECT=1 $(CARGO) test --locked --workspace --manifest-path Experiments/PersistentTerminal/Cargo.toml

# The small Mac app of Salomoniko step 3 (docs/platform-boundary.md): Swift over the
# client binding's static library. Shipped nowhere; the live gate runs its self-test.
# Linked with dead-code stripping: without it the Rust standard library brings its
# process-starting code along unused. Built aside and moved into place only once its
# imports include none of: posix_spawn*, fork, vfork, forkpty, exec*, system, popen
# (with any $-suffixed variant), NSTask (Foundation's Process), NSUser*Task,
# NSAppleScript, NSWorkspace, dlopen, dlsym, NSClassFromString, objc_getClass,
# objc_lookUpClass. An iPhone app can start no program; this list is a guard, not a proof.
CLIENT_APP = .build/kajo-client-app
CLIENT_BINDING = $(CARGO_TARGET_DIR)/release/libkajo_client_binding.a
CLIENT_APP_REFUSED = ^_(posix_spawn[a-z_]*|fork|vfork|forkpty|exec[A-Za-z]*|system|popen|dlopen|dlsym|NSClassFromString|objc_getClass|objc_lookUpClass)(\$$.*)?$$|NSTask|NSUser[A-Za-z]*Task|NSAppleScript|NSWorkspace|10Foundation7Process
client-app:
	@rm -f $(CLIENT_APP) $(CLIENT_APP).new
	# The SSH client's C and assembly (ring) are built for the app's macOS, not this one.
	CFLAGS_$(subst arm64,aarch64,$(shell uname -m))_apple_darwin=-mmacosx-version-min=14.0 \
	  $(CARGO) build --locked --release --manifest-path Experiments/PersistentTerminal/Cargo.toml -p kajo-client-binding --features ssh
	@mkdir -p .build
	xcrun swiftc -target $(TARGET) -swift-version 5 -warnings-as-errors -O \
		-I Experiments/PersistentTerminal/client-binding/include \
		Experiments/PersistentTerminal/client-app/main.swift \
		Experiments/PersistentTerminal/client-app/SessionEvent.swift \
		Experiments/PersistentTerminal/client-app/Session.swift \
		Experiments/PersistentTerminal/client-app/SelfTest.swift \
		Experiments/PersistentTerminal/client-app/Screen.swift "$(CLIENT_BINDING)" \
		-framework AppKit -Xlinker -dead_strip -o $(CLIENT_APP).new
	@out=$$(nm -u $(CLIENT_APP).new); rc=$$?; \
	  test $$rc = 0 -a -n "$$out" || { echo "client app: could not read its imports" >&2; exit 1; }; \
	  hits=$$(printf '%s\n' "$$out" | grep -E '$(CLIENT_APP_REFUSED)'); grc=$$?; \
	  test $$grc -le 1 || { echo "client app: could not check its imports" >&2; exit 1; }; \
	  test -z "$$hits" || { printf '%s\n' "$$hits" >&2; \
	  echo "client app: it imports a way to start a program; see docs/platform-boundary.md" >&2; exit 1; }
	mv -f $(CLIENT_APP).new $(CLIENT_APP)

# The phone app, first slice (docs/salomoniko.md, step 4): the same self-test and painter
# in an iPhone app, for the iOS simulator. Needs Xcode with the iOS platform, and once:
# rustup target add aarch64-apple-ios-sim. Ad hoc signed, which only the simulator takes;
# the same import guard as the Mac app. Shipped nowhere.
#
# `make phone-device` builds the same app for an iPhone, after rustup target add
# aarch64-apple-ios. It is not signed: an iPhone takes it only with a person's own
# identity and provisioning profile.
PHONE_FOR = simulator
PHONE_APP_simulator = .build/KajoPhone.app
PHONE_RUST_simulator = aarch64-apple-ios-sim
PHONE_SWIFT_simulator = --sdk iphonesimulator swiftc -target arm64-apple-ios17.0-simulator
PHONE_APP_device = .build/device/KajoPhone.app
PHONE_RUST_device = aarch64-apple-ios
PHONE_SWIFT_device = --sdk iphoneos swiftc -target arm64-apple-ios17.0
PHONE_APP = $(or $(PHONE_APP_$(PHONE_FOR)),$(error PHONE_FOR is simulator or device, not "$(PHONE_FOR)"))
# Names the Objective-C runtime calls on every object. An @objc method with one of them
# replaces the runtime's own: `release` made the terminal screen spin forever when opened.
# Refused for every method without arguments in the phone app's sources, @objc or not
# (the attribute may sit on another line), as an @objc(name), and as an @objc property,
# whose getter takes the same name.
OBJC_RESERVED = release|retain|autorelease|retainCount|dealloc|finalize|copy|mutableCopy|zone|hash|description|debugDescription|class|superclass|self|isProxy
PHONE_BINDING = $(CARGO_TARGET_DIR)/$(PHONE_RUST_$(PHONE_FOR))/release/libkajo_client_binding.a
.PHONY: phone-app phone-device
# Screen decoding and the composer's decisions: no simulator and no host.
PHONE_LOGIC = Experiments/PersistentTerminal/client-app/Screen.swift \
	Experiments/PersistentTerminal/client-app/GridText.swift \
	Experiments/PersistentTerminal/client-app/SessionEvent.swift \
	Experiments/PersistentTerminal/phone-app/MachineStore.swift \
	Experiments/PersistentTerminal/phone-app/Composing.swift \
	Experiments/PersistentTerminal/phone-app/Work.swift \
	Experiments/PersistentTerminal/phone-app/Reading.swift \
	Experiments/PersistentTerminal/phone-app/Above.swift \
	Experiments/PersistentTerminal/phone-app/TypeSize.swift \
	Experiments/PersistentTerminal/phone-app/ComposingTests.swift
.PHONY: phone-logic-test
phone-logic-test:
	@mkdir -p .build
	xcrun swiftc -swift-version 5 -warnings-as-errors $(PHONE_LOGIC) -o .build/phone-logic-test
	.build/phone-logic-test

# What one changed screen costs a native viewer: time, allocations and JSON bytes, first in
# the binding, then from the same events to painted pixels. Not part of the gate.
.PHONY: screen-costs
screen-costs:
	@mkdir -p .build
	xcrun swiftc -O -swift-version 5 -warnings-as-errors $(PHONE_LOGIC) -o .build/screen-costs
	KAJO_SCREEN_EVENTS="$(CURDIR)/.build/screen-events" $(CARGO) test --locked --release \
		--manifest-path Experiments/PersistentTerminal/Cargo.toml -p kajo-client-binding --lib \
		-- native_bridge_stages --ignored --nocapture
	.build/screen-costs --costs .build/screen-events

phone-app: $(if $(filter simulator,$(PHONE_FOR)),phone-logic-test)
	@rm -rf $(PHONE_APP) $(PHONE_APP).new
	@hits=$$(grep -nE 'func[[:space:]]+`?($(OBJC_RESERVED))`?[[:space:]]*\([[:space:]]*\)|@objc[[:space:]]*\([[:space:]]*($(OBJC_RESERVED))[[:space:]]*\)|@objc[^/]*var[[:space:]]+`?($(OBJC_RESERVED))`?[^A-Za-z0-9_]' \
	  Experiments/PersistentTerminal/phone-app/*.swift \
	  Experiments/PersistentTerminal/client-app/SessionEvent.swift \
	  Experiments/PersistentTerminal/client-app/Session.swift \
	  Experiments/PersistentTerminal/client-app/SelfTest.swift Experiments/PersistentTerminal/client-app/Screen.swift); rc=$$?; \
	  test $$rc -le 1 || { echo "phone app: could not check its method names" >&2; exit 1; }; \
	  test -z "$$hits" || { printf '%s\n' "$$hits" >&2; \
	  echo "phone app: a method takes a name the Objective-C runtime owns; as an @objc method the app would hang or crash" >&2; exit 1; }
	IPHONEOS_DEPLOYMENT_TARGET=17.0 \
	  $(CARGO) build --locked --release --manifest-path Experiments/PersistentTerminal/Cargo.toml -p kajo-client-binding --features ssh --target $(PHONE_RUST_$(PHONE_FOR))
	@mkdir -p $(PHONE_APP).new
	xcrun $(PHONE_SWIFT_$(PHONE_FOR)) -swift-version 5 -warnings-as-errors -O \
		-I Experiments/PersistentTerminal/client-binding/include \
		Experiments/PersistentTerminal/phone-app/main.swift \
		Experiments/PersistentTerminal/phone-app/Look.swift \
		Experiments/PersistentTerminal/phone-app/MachineStore.swift \
		Experiments/PersistentTerminal/phone-app/SSH.swift \
		Experiments/PersistentTerminal/phone-app/Home.swift \
		Experiments/PersistentTerminal/phone-app/Work.swift \
		Experiments/PersistentTerminal/phone-app/AddMachine.swift \
		Experiments/PersistentTerminal/phone-app/Terminals.swift \
		Experiments/PersistentTerminal/phone-app/Attachment.swift \
		Experiments/PersistentTerminal/phone-app/Watch.swift \
		Experiments/PersistentTerminal/phone-app/Runway.swift \
		Experiments/PersistentTerminal/phone-app/Reading.swift \
		Experiments/PersistentTerminal/phone-app/Above.swift \
		Experiments/PersistentTerminal/phone-app/TypeSize.swift \
		Experiments/PersistentTerminal/phone-app/AboveView.swift \
		Experiments/PersistentTerminal/phone-app/TextPage.swift \
		Experiments/PersistentTerminal/client-app/GridText.swift \
		Experiments/PersistentTerminal/phone-app/Composing.swift \
		Experiments/PersistentTerminal/phone-app/Dictation.swift \
		Experiments/PersistentTerminal/client-app/SessionEvent.swift \
		Experiments/PersistentTerminal/client-app/Session.swift \
		Experiments/PersistentTerminal/client-app/SelfTest.swift \
		Experiments/PersistentTerminal/client-app/Screen.swift "$(PHONE_BINDING)" \
		-framework UIKit -framework Speech -framework AVFoundation -Xlinker -dead_strip -o $(PHONE_APP).new/KajoPhone
	cp Experiments/PersistentTerminal/phone-app/Info.plist $(PHONE_APP).new/Info.plist
	cp Experiments/PersistentTerminal/phone-app/fonts/Geist-Variable.ttf \
		Experiments/PersistentTerminal/phone-app/fonts/GeistMono-Variable.ttf \
		Experiments/PersistentTerminal/phone-app/fonts/OFL.txt $(PHONE_APP).new/
	sips -z 512 512 assets/branding/kajo-master.png --out $(PHONE_APP).new/kajo-512.png >/dev/null
	sips -z 120 120 assets/branding/kajo-square-1024.png --out $(PHONE_APP).new/AppIcon60x60@2x.png >/dev/null
	sips -z 180 180 assets/branding/kajo-square-1024.png --out $(PHONE_APP).new/AppIcon60x60@3x.png >/dev/null
	@out=$$(nm -u $(PHONE_APP).new/KajoPhone); rc=$$?; \
	  test $$rc = 0 -a -n "$$out" || { echo "phone app: could not read its imports" >&2; exit 1; }; \
	  hits=$$(printf '%s\n' "$$out" | grep -E '$(CLIENT_APP_REFUSED)'); grc=$$?; \
	  test $$grc -le 1 || { echo "phone app: could not check its imports" >&2; exit 1; }; \
	  test -z "$$hits" || { printf '%s\n' "$$hits" >&2; \
	  echo "phone app: it imports a way to start a program; see docs/platform-boundary.md" >&2; exit 1; }
	@if [ "$(PHONE_FOR)" = device ]; then \
	  plutil -replace CFBundleSupportedPlatforms -json '["iPhoneOS"]' $(PHONE_APP).new/Info.plist; \
	else codesign --force --sign - $(PHONE_APP).new; fi
	mv $(PHONE_APP).new $(PHONE_APP)

# The logic test runs once, before either build, also with -j.
phone-device: phone-logic-test
	@$(MAKE) phone-app PHONE_FOR=device

# Runs the phone app's self-test in an iPhone simulator, against a local sshd and host
# (the ignored live test). Boots the first available iPhone unless KAJO_SIMULATOR names
# one, and leaves it running. The landscape check needs the software keyboard:
# in Simulator, turn off I/O > Keyboard > Connect Hardware Keyboard.
.PHONY: phone-test
phone-test: phone-app
	@test -n "$(KAJO_VT_LIB_DIR)" || { echo 'Provision .build/persistent-vt with the verified engine first.' >&2; exit 2; }
	$(CARGO) build --locked --bin kajo
	$(CARGO) test --locked --manifest-path Experiments/PersistentTerminal/Cargo.toml --test lifecycle -- --ignored --nocapture the_phone_app

# The client core (docs/platform-boundary.md): its tests pass, it builds for iOS, and it
# has no dependencies and nothing that starts processes or touches the network, files,
# threads, the environment, standard input or output, or OS handles. Needs, once:
# rustup target add aarch64-apple-ios.
CORE = Experiments/PersistentTerminal/client-core
CORE_WORDS = process|net|os|fs|thread|env|option_env|path|include|include_str|include_bytes|stdin|stdout|stderr|print|println|eprint|eprintln|dbg
client-core-check: client-core-words client-core-deps client-core-symbols
	$(CARGO) test --locked --manifest-path $(CORE)/Cargo.toml

# Every Rust file in the crate, tests included; whole-line comments are skipped. A word in
# a string or a trailing comment also fails: reword it.
client-core-words:
	@out=$$(grep -rn -E '\b($(CORE_WORDS))\b' --include='*.rs' $(CORE)); rc=$$?; \
	  test $$rc -le 1 || { echo "client core: could not read its sources" >&2; exit 1; }; \
	  hits=$$(printf '%s\n' "$$out" | grep -v -E '^[^:]*:[0-9]+:[[:space:]]*//' | grep -v '^$$'); \
	  test -z "$$hits" || { printf '%s\n' "$$hits" >&2; \
	  echo "client core: no processes, network, files, threads, environment, standard I/O, OS handles or included files; see docs/platform-boundary.md" >&2; exit 1; }

# Any target, any feature, dev-dependencies included: the tree is the crate alone.
client-core-deps:
	@n=$$($(CARGO) tree --locked --manifest-path $(CORE)/Cargo.toml --target all --all-features -e normal,build,dev --prefix none | wc -l | tr -d ' '); \
	  test "$$n" = 1 || { echo "client core: it has dependencies; see docs/platform-boundary.md" >&2; exit 1; }

# Built for iOS, its compiled code calls nothing in std's process, network, file, thread,
# environment, OS or standard I/O parts. Generic code is compiled where it is used, so
# this complements the word check rather than replacing it.
client-core-symbols:
	$(CARGO) build --locked --manifest-path $(CORE)/Cargo.toml --target aarch64-apple-ios
	@dir=$$($(CARGO) metadata --format-version 1 --no-deps --manifest-path $(CORE)/Cargo.toml | sed -E 's/.*"target_directory":"([^"]*)".*/\1/'); \
	  lib="$$dir/aarch64-apple-ios/debug/libkajo_client_core.rlib"; \
	  test -f "$$lib" || { echo "client core: no iOS library at $$lib" >&2; exit 1; }; \
	  out=$$(nm -u -C "$$lib" 2>&1); rc=$$?; \
	  test $$rc = 0 || { printf '%s\n' "$$out" >&2; echo "client core: nm failed on the iOS library" >&2; exit 1; }; \
	  syms=$$(printf '%s\n' "$$out" | grep -v ': no symbols$$'); \
	  ! printf '%s\n' "$$syms" | grep -q -E 'nm: (error|warning)' || { printf '%s\n' "$$syms" | grep -E 'nm: (error|warning)' >&2; echo "client core: nm reported a problem" >&2; exit 1; }; \
	  printf '%s\n' "$$syms" | grep -q 'core::' || { echo "client core: no Rust symbols read from the iOS library" >&2; exit 1; }; \
	  ! printf '%s\n' "$$syms" | grep -q -E '(^|[[:space:]])_+(ZN[0-9]|R[A-Z][A-Za-z0-9_]*)' || { echo "client core: nm left symbols undemangled" >&2; exit 1; }; \
	  hits=$$(printf '%s\n' "$$syms" | grep -E 'std::(process|net|fs|thread|env|os|io::stdio)|std::sys::'); \
	  test -z "$$hits" || { printf '%s\n' "$$hits" >&2; \
	  echo "client core: its iOS build calls processes, network, files, threads, environment, standard I/O or OS code; see docs/platform-boundary.md" >&2; exit 1; }

APP = .build/Kajo.app
APP_EXECUTABLE = $(APP)/Contents/MacOS/kajo
CLI = .build/kajo
GIT_PLUGIN = .build/kajo-git
WORKFLOW_PLUGIN = .build/kajo-workflow
BRANDING = assets/branding
OS = $(shell uname -s)
ARCH = $(shell uname -m)
# The one version, from Cargo.toml; archives and packages are named with it.
VERSION = $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCHIVE_SUFFIX =
# Distribution builds name their packaged Rust, such as cargo-1.97.
CARGO ?= cargo
PREFIX ?= $(HOME)/.local
CARGO_TARGET_DIR ?= $(abspath .build/cargo)
export CARGO_TARGET_DIR
RUST_SOURCES = $(wildcard rust/*.rs) $(wildcard plugins/*.json) Cargo.toml Cargo.lock
RUST_CORE = $(CARGO_TARGET_DIR)/release/libkajo.a
CORE_SOURCES = Sources/Instrument.swift Sources/Transport.swift
MAC_SOURCES = $(wildcard Sources/*.swift)
SWIFT_BUILD = $(abspath .build/swiftpm)
SWIFT_EXECUTABLE = $(SWIFT_BUILD)/release/kajo-macos
TARGET = $(shell uname -m)-apple-macosx14.0
GHOSTTY_SRC ?= .build/ghostty-src
GHOSTTY_COMMIT = 83fb95624b0439ee660c2679b43b38c8b63769cd
GHOSTTY_SLICE ?= $(GHOSTTY_SRC)/macos/GhosttyKit.xcframework/macos-$(shell uname -m)
GHOSTTY_RESOURCES ?= $(abspath $(GHOSTTY_SRC)/zig-out/share/ghostty)
GHOSTTY_PROBE = Experiments/GhosttySurface/main.swift

ifeq ($(OS),Linux)
# Ghostty's engine is the default where it is qualified, as on the Mac. The VTE app stays
# independently buildable, without the VT library, as the way back.
QUALIFIED_ENGINE := $(if $(filter aarch64 x86_64,$(ARCH)),ghostty,vte)
KAJO_ENGINE ?= $(QUALIFIED_ENGINE)
LINUX_TOOLS = kajo kajo-git kajo-workflow kajo-desktop
ifeq ($(KAJO_ENGINE),ghostty)
LINUX_DIR = $(abspath .build)/ghostty-linux
LINUX_TOOLS += kajo-host
DESKTOP_FEATURE = ghostty-pane
VENDOR_SYNC = --sync Experiments/PersistentTerminal/Cargo.toml
# Cargo's own copy of the app, for the tests, does not know where the library is.
DESKTOP_TEST = LD_LIBRARY_PATH="$(LINUX_DIR)" $(CARGO) test
build: ghostty-desktop
else ifeq ($(KAJO_ENGINE),vte)
LINUX_DIR = $(abspath .build)
# Only the default build carries the plain archive name.
ARCHIVE_SUFFIX = $(if $(filter ghostty,$(QUALIFIED_ENGINE)),-vte)
DESKTOP_FEATURE = linux-desktop
DESKTOP_TEST = $(CARGO) test
build: $(CLI) $(GIT_PLUGIN) $(WORKFLOW_PLUGIN) .build/kajo-desktop
else
$(error Set KAJO_ENGINE to vte or ghostty)
endif

.build/kajo-desktop: $(RUST_SOURCES) Makefile
	$(CARGO) build --locked --release --features linux-desktop --bin kajo-desktop
	install -m 755 "$(CARGO_TARGET_DIR)/release/kajo-desktop" $@

run: build
	"$(LINUX_DIR)/kajo-desktop"

# The app finds the library beside itself, or in lib/kajo once it is installed.
# run-ghostty gives it a profile of its own, to try it beside the installed app.
.PHONY: ghostty-library ghostty-desktop run-ghostty
GHOSTTY_DESKTOP = $(abspath .build)/ghostty-linux
GHOSTTY_RPATH = -C 'link-arg=-Wl,-rpath,$$ORIGIN:$$ORIGIN/../lib/kajo'
ghostty-library:
	@test -n "$(KAJO_VT_LIB_DIR)" || { echo 'Set KAJO_VT_LIB_DIR to the pinned library directory (see docs/terminal.md). KAJO_ENGINE=vte builds without it.' >&2; exit 2; }

ghostty-desktop: ghostty-library $(CLI) $(GIT_PLUGIN) $(WORKFLOW_PLUGIN)
	$(CARGO) rustc --locked --release --features ghostty-pane --bin kajo-desktop -- $(GHOSTTY_RPATH)
	KAJO_VT_BESIDE_APP=1 $(CARGO) rustc --locked --release --manifest-path Experiments/PersistentTerminal/Cargo.toml --bin kajo-host -- $(GHOSTTY_RPATH)
	install -d "$(GHOSTTY_DESKTOP)"
	install -m 755 "$(CARGO_TARGET_DIR)/release/kajo-desktop" "$(CARGO_TARGET_DIR)/release/kajo-host" $(CLI) $(GIT_PLUGIN) $(WORKFLOW_PLUGIN) "$(GHOSTTY_DESKTOP)/"
	install -m 755 "$(KAJO_VT_LIB_DIR)/libghostty-vt.so" "$(GHOSTTY_DESKTOP)/libghostty-vt.so.1"
	@for program in kajo-desktop kajo-host; do \
		folders=$$(readelf -d "$(GHOSTTY_DESKTOP)/$$program" | sed -n 's/.*R[UN]*PATH.*\[\(.*\)\]/\1/p'); \
		test "$$folders" = '$$ORIGIN:$$ORIGIN/../lib/kajo' || { \
		echo "$$program looks for the engine in '$$folders', not only beside itself" >&2; exit 1; }; done

run-ghostty: ghostty-desktop
	install -d -m 700 "$(GHOSTTY_DESKTOP)/profile"
	KAJO_DATA_DIR="$(GHOSTTY_DESKTOP)/profile" "$(GHOSTTY_DESKTOP)/kajo-desktop"

install: build
ifeq ($(KAJO_ENGINE),vte)
	# The Ghostty build has more files; copying over it would leave them behind.
	@if test -e "$(PREFIX)/lib/kajo/libghostty-vt.so.1"; then \
		echo 'Move $(PREFIX)/bin/kajo-host and $(PREFIX)/lib/kajo aside before going back to VTE.' >&2; exit 2; fi
endif
	install -d "$(PREFIX)/bin" "$(PREFIX)/share/applications" "$(PREFIX)/share/doc/kajo"
	install -m 755 $(addprefix "$(LINUX_DIR)"/,$(LINUX_TOOLS)) "$(PREFIX)/bin/"
ifeq ($(KAJO_ENGINE),ghostty)
	install -d "$(PREFIX)/lib/kajo"
	install -m 755 "$(LINUX_DIR)/libghostty-vt.so.1" "$(PREFIX)/lib/kajo/"
	install -m 644 packaging/Ghostty-LICENSE "$(PREFIX)/share/doc/kajo/"
endif
	install -m 644 packaging/app.kajo.instrument.desktop "$(PREFIX)/share/applications/"
	set -e; for size in 16 32 48 64 128 256 512; do \
		dir="$(PREFIX)/share/icons/hicolor/$${size}x$${size}/apps"; \
		install -d "$$dir"; \
		install -m 644 "$(BRANDING)/kajo-$$size.png" "$$dir/app.kajo.instrument.png"; \
	done
	install -m 644 LICENSE "$(PREFIX)/share/doc/kajo/"

package: build
	@set -e; stage=$$(mktemp -d "$(abspath .build)/package.XXXXXX"); \
		trap 'rm -rf "$$stage"' EXIT; \
		$(MAKE) install PREFIX="$$stage"; \
		tar -czf "$$stage/kajo.tar.gz" -C "$$stage" bin share $(if $(filter ghostty,$(KAJO_ENGINE)),lib); \
		mv "$$stage/kajo.tar.gz" ".build/kajo-$(VERSION)-linux-$(ARCH)$(ARCHIVE_SUFFIX).tar.gz"

test-core test:
	$(CARGO) test --locked --lib --test git_plugin --test contract --test plugin_host

test-desktop: build
	$(DESKTOP_TEST) --locked --release --features $(DESKTOP_FEATURE) --test desktop

# The terminal probes send X11 keys and clicks, so they get a display of their own and stay
# off the desktop, also under Wayland. TEST_DISPLAY= uses the display that is there.
TEST_SCREEN ?= 1280x1024x24
TEST_DISPLAY ?= env -u WAYLAND_DISPLAY xvfb-run -a -s "-screen 0 $(TEST_SCREEN)"
test-terminal: build
	$(TEST_DISPLAY) env GDK_BACKEND=x11 $(DESKTOP_TEST) --locked --release --features $(DESKTOP_FEATURE) --bin kajo-desktop --test terminal

GHOSTTY ?= ghostty
.PHONY: compare-terminal probe-typing probe-views
compare-terminal: build
	python3 Tests/wayland-output.py "$(LINUX_DIR)/kajo-desktop" "$(GHOSTTY)"

probe-typing: build
	python3 Tests/wayland-output.py --typing "$(LINUX_DIR)/kajo-desktop"
else
# Ghostty's engine is the default where it is qualified, on Apple silicon.
# The CPU decides, never a stale library in .build. The SwiftTerm app stays
# independently buildable, even without the VT toolchain, as the way back.
QUALIFIED_ENGINE := $(if $(filter arm64,$(ARCH)),ghostty,swiftterm)
KAJO_ENGINE ?= $(QUALIFIED_ENGINE)
ifeq ($(KAJO_ENGINE),ghostty)
MAC_DIR = .build/ghostty
MAC_TOOLS = kajo kajo-git kajo-workflow kajo-host
VENDOR_SYNC = --sync Experiments/PersistentTerminal/Cargo.toml
build: desktop
else ifeq ($(KAJO_ENGINE),swiftterm)
MAC_DIR = .build
MAC_TOOLS = kajo kajo-git kajo-workflow
# Only the default build carries the plain archive name.
ARCHIVE_SUFFIX = $(if $(filter ghostty,$(QUALIFIED_ENGINE)),-swiftterm)
build: $(APP_EXECUTABLE) $(CLI)
else
$(error Set KAJO_ENGINE to swiftterm or ghostty)
endif

# Also usable as a standalone pane for timing comparisons.
.PHONY: mac-pane test-mac-pane
PANE_DIR = Experiments/PersistentTerminal/mac-pane
mac-pane: $(APP_EXECUTABLE) persistent
	$(CARGO) rustc --release --locked --manifest-path Experiments/PersistentTerminal/Cargo.toml --lib --crate-type staticlib
	xcrun swiftc -target $(TARGET) -swift-version 5 -warnings-as-errors -O -whole-module-optimization -D KAJO_NATIVE \
		-I include -I "$(SWIFT_BUILD)/release" -import-objc-header $(PANE_DIR)/pane.h \
		$(MAC_SOURCES) $(PANE_DIR)/*.swift Experiments/PersistentTerminal/client-app/GridText.swift Experiments/PersistentTerminal/client-app/Screen.swift \
		"$(SWIFT_BUILD)/release/SwiftTerm.o" "$(RUST_CORE)" "$(CARGO_TARGET_DIR)/release/libkajo_host.a" \
		-o .build/kajo-mac-pane

test-mac-pane: mac-pane
	.build/kajo-mac-pane --swiftterm-reference
	.build/kajo-mac-pane --native-probe

# Exercise the full app and sibling CLI without replacing the rollback build.
.PHONY: desktop test-ghostty-desktop
DESKTOP_DIR = .build/ghostty
DESKTOP_APP = $(DESKTOP_DIR)/Kajo.app
DESKTOP_BIN = $(DESKTOP_APP)/Contents/MacOS
desktop: mac-pane packaging/Ghostty-LICENSE
	@test "$(ARCH)" = arm64 || { echo "The macOS VT archive is only qualified for arm64." >&2; exit 2; }
	mkdir -p $(DESKTOP_DIR)
	rm -rf .build/ghostty/Kajo.app
	ditto $(APP) $(DESKTOP_APP)
	install -m 755 .build/kajo-mac-pane $(DESKTOP_BIN)/kajo
	install -m 755 .build/kajo-host $(DESKTOP_BIN)/kajo-host
	install -m 755 $(CLI) $(DESKTOP_BIN)/kajo-cli
	install -m 644 packaging/Ghostty-LICENSE $(DESKTOP_APP)/Contents/Resources/
	install -m 755 $(CLI) $(GIT_PLUGIN) $(WORKFLOW_PLUGIN) .build/kajo-host $(DESKTOP_DIR)/
	codesign --force --sign - $(DESKTOP_APP)
	codesign --verify --deep --strict $(DESKTOP_APP)

test-ghostty-desktop:
	$(MAKE) KAJO_ENGINE=ghostty test-desktop test-terminal

$(RUST_CORE): $(RUST_SOURCES) Makefile
	$(CARGO) build --locked --release --lib

$(SWIFT_EXECUTABLE): $(MAC_SOURCES) Package.swift Package.resolved include/kajo.h include/module.modulemap $(RUST_CORE) Makefile
	KAJO_RUST_CORE="$(abspath $(RUST_CORE))" xcrun swift build --scratch-path "$(SWIFT_BUILD)" --disable-automatic-resolution --jobs 4 --configuration release --product kajo-macos

$(APP_EXECUTABLE): $(SWIFT_EXECUTABLE) $(GIT_PLUGIN) $(WORKFLOW_PLUGIN) Info.plist $(BRANDING)/kajo.icns LICENSE Makefile
	mkdir -p $(APP)/Contents/MacOS $(APP)/Contents/Resources
	cp Info.plist $(APP)/Contents/Info.plist
	install -m 644 $(BRANDING)/kajo.icns $(APP)/Contents/Resources/kajo.icns
	cp LICENSE $(APP)/Contents/Resources/
	install -m 644 "$(SWIFT_BUILD)/checkouts/SwiftTerm/LICENSE" $(APP)/Contents/Resources/SwiftTerm-LICENSE
	install -m 755 "$(SWIFT_EXECUTABLE)" $@
	install -m 755 $(GIT_PLUGIN) $(APP)/Contents/MacOS/kajo-git
	install -m 755 $(WORKFLOW_PLUGIN) $(APP)/Contents/MacOS/kajo-workflow
	codesign --force --sign - $(APP)

run: build
	open $(MAC_DIR)/Kajo.app

test: .build/kajo-tests typecheck-swift
	$(CARGO) test --locked --lib --test git_plugin --test contract --test plugin_host --test install
	.build/kajo-tests

# Type-check every app source; the harness above compiles only the bridge.
# The first run fetches and builds SwiftTerm (about a minute); later runs
# take seconds.
typecheck-swift:
	xcrun swift build --scratch-path "$(SWIFT_BUILD)" --disable-automatic-resolution --jobs 4 --target SwiftTerm
	xcrun swiftc -target $(TARGET) -swift-version 5 -warnings-as-errors -typecheck -I include \
		-I "$$(xcrun swift build --scratch-path "$(SWIFT_BUILD)" --disable-automatic-resolution --show-bin-path)" \
		$(MAC_SOURCES)
	xcrun swiftc -target $(TARGET) -swift-version 5 -warnings-as-errors -typecheck -I include \
		-I "$$(xcrun swift build --scratch-path "$(SWIFT_BUILD)" --disable-automatic-resolution --show-bin-path)" \
		-D KAJO_NATIVE -import-objc-header $(PANE_DIR)/pane.h $(MAC_SOURCES) \
		$(PANE_DIR)/*.swift Experiments/PersistentTerminal/client-app/GridText.swift Experiments/PersistentTerminal/client-app/Screen.swift

test-core: .build/kajo-tests
	.build/kajo-tests --core-only

test-desktop: build .build/kajo-tests
	.build/kajo-tests --desktop $(MAC_DIR)/Kajo.app/Contents/MacOS/kajo $(MAC_DIR)/kajo

test-terminal: build
ifeq ($(KAJO_ENGINE),ghostty)
	cmp $(CLI) $(DESKTOP_BIN)/kajo-cli
	rustc --edition 2024 --test Experiments/PersistentTerminal/validation/launch.rs -o .build/launch-tests
	.build/launch-tests
	KAJO_PROBE_OWN_SHELL=0 $(DESKTOP_BIN)/kajo --launch-probe
	$(DESKTOP_BIN)/kajo --workspace-probe
	$(DESKTOP_BIN)/kajo --repository-probe
	$(DESKTOP_BIN)/kajo --shortcut-probe
	$(DESKTOP_BIN)/kajo --deck-probe
	# Keep visible echo sampling away from the test-desktop launch/quit cycle.
	$(DESKTOP_BIN)/kajo --native-probe
else
	$(APP_EXECUTABLE) --terminal-probe
	$(APP_EXECUTABLE) --launch-probe
	$(APP_EXECUTABLE) --workspace-probe
	$(APP_EXECUTABLE) --repository-probe
	$(APP_EXECUTABLE) --shortcut-probe
	$(APP_EXECUTABLE) --deck-probe
endif

# Opens every bundled plugin view on a demo repository and renders the
# window to .build/views/<view>.png. Uses the Toimija, Sykli, Ohjaa and Vessa
# installed here; a view whose tool is missing is skipped. Knowledge and
# Digest show your own data: their images need KAJO_PROBE_PERSONAL=1.
probe-views: build
	KAJO_PROBE_IMAGES="$(abspath .build/views)" $(MAC_DIR)/Kajo.app/Contents/MacOS/kajo --views-probe

GHOSTTY ?= /Applications/Ghostty.app/Contents/MacOS/ghostty
.PHONY: compare-terminal
compare-terminal: build .build/kajo-tests
	.build/kajo-tests --compare-terminal $(MAC_DIR)/Kajo.app/Contents/MacOS/kajo "$(GHOSTTY)"

APPLICATIONS ?= $(HOME)/Applications
install: build
	# kajo open takes the app beside itself first, so one there would hide this one.
	@if test "$(APPLICATIONS)" != "$(PREFIX)/bin" && test -e "$(PREFIX)/bin/Kajo.app"; then \
		echo 'Move $(PREFIX)/bin/Kajo.app aside, or set APPLICATIONS="$(PREFIX)/bin" to install there.' >&2; exit 2; fi
ifeq ($(KAJO_ENGINE),ghostty)
	# PREFIX used to hold this app too, beside the usual one. Now one there would replace
	# that, or be opened in place of the one in /Applications. Never do either unasked.
	@if test "$(origin APPLICATIONS)" = file && test "$(PREFIX)" != "$(HOME)/.local"; then \
		echo 'Say where the app goes too: APPLICATIONS="$(PREFIX)/bin" for one beside yours, or APPLICATIONS="$(APPLICATIONS)" for the usual place.' >&2; exit 2; fi
else
	# The Ghostty app has more files; copying over it would leave them behind.
	@if test -e "$(APPLICATIONS)/Kajo.app/Contents/MacOS/kajo-host"; then \
		echo 'Move the existing Ghostty build aside before rolling back.' >&2; exit 2; fi
endif
	install -d "$(APPLICATIONS)" "$(PREFIX)/bin"
	ditto $(MAC_DIR)/Kajo.app "$(APPLICATIONS)/Kajo.app"
	install -m 755 $(addprefix $(MAC_DIR)/,$(MAC_TOOLS)) "$(PREFIX)/bin/"

package: build
	@set -e; archive=$$(mktemp "$(abspath .build)/package.XXXXXX"); \
		trap 'rm -f "$$archive"' EXIT; \
		COPYFILE_DISABLE=1 tar --no-xattrs -czf "$$archive" -C $(MAC_DIR) Kajo.app $(MAC_TOOLS); \
		mv "$$archive" ".build/kajo-$(VERSION)-macos-$(ARCH)$(ARCHIVE_SUFFIX).tar.gz"

# The pane's text and places need no window.
GRID_SOURCES = Experiments/PersistentTerminal/client-app/GridText.swift $(PANE_DIR)/PaneTheme.swift $(PANE_DIR)/KeyboardLayout.swift Experiments/PersistentTerminal/client-app/Screen.swift
.build/kajo-tests: $(CORE_SOURCES) $(GRID_SOURCES) Tests/main.swift include/kajo.h include/module.modulemap $(RUST_CORE) $(GIT_PLUGIN) Makefile
	mkdir -p .build
	xcrun swiftc -target $(TARGET) -warnings-as-errors -I include $(CORE_SOURCES) $(GRID_SOURCES) Tests/main.swift "$(RUST_CORE)" -o $@
endif

cli: $(CLI)

# The committed tree at HEAD with every crate vendored, for builds without a
# network (Copr, Launchpad): .build/kajo-$(VERSION).tar.gz.
source:
	mkdir -p .build
	CARGO="$(CARGO)" packaging/source.sh "$(VERSION)" "$(abspath .build)/kajo-$(VERSION)$(ARCHIVE_SUFFIX).tar.gz" $(VENDOR_SYNC)

$(CLI): $(RUST_SOURCES) Makefile
	mkdir -p .build
	$(CARGO) build --locked --release --bin kajo
	install -m 755 "$(CARGO_TARGET_DIR)/release/kajo" $@

$(GIT_PLUGIN): $(RUST_SOURCES) Makefile
	mkdir -p .build
	$(CARGO) build --locked --release --bin kajo-git
	install -m 755 "$(CARGO_TARGET_DIR)/release/kajo-git" $@

$(WORKFLOW_PLUGIN): $(RUST_SOURCES) Makefile
	mkdir -p .build
	$(CARGO) build --locked --release --bin kajo-workflow
	install -m 755 "$(CARGO_TARGET_DIR)/release/kajo-workflow" $@

ghostty-probe-typecheck:
	@test "$$(git -C "$(GHOSTTY_SRC)" rev-parse HEAD)" = "$(GHOSTTY_COMMIT)" || { echo 'Expected a Ghostty v1.4.0 checkout; see docs/terminal.md.' >&2; exit 1; }
	git -C "$(GHOSTTY_SRC)" diff --quiet HEAD -- include/ghostty.h include/module.modulemap
	mkdir -p .build/ghostty-probe-headers
	cp "$(GHOSTTY_SRC)/include/ghostty.h" "$(GHOSTTY_SRC)/include/module.modulemap" .build/ghostty-probe-headers/
	xcrun swiftc -target $(TARGET) -warnings-as-errors -typecheck -I .build/ghostty-probe-headers $(GHOSTTY_PROBE)

ghostty-probe: ghostty-probe-typecheck
	@test -f "$(GHOSTTY_SLICE)/libghostty-internal.a" || { echo 'Missing the full GhosttyKit static archive; see docs/terminal.md.' >&2; exit 1; }
	xcrun swiftc -target $(TARGET) -warnings-as-errors -I .build/ghostty-probe-headers $(GHOSTTY_PROBE) \
		"$(GHOSTTY_SLICE)/libghostty-internal.a" -lc++ -framework Carbon -framework CoreGraphics \
		-framework CoreText -framework CoreVideo -framework QuartzCore -framework IOSurface \
		-framework Metal -framework IOKit -o .build/ghostty-surface-probe
	GHOSTTY_RESOURCES_DIR="$(GHOSTTY_RESOURCES)" .build/ghostty-surface-probe
