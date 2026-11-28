.PHONY: build run test test-core test-desktop ghostty-probe-typecheck ghostty-probe
.DELETE_ON_ERROR:

APP = .build/Kajo.app
SOURCES = $(wildcard Sources/*.swift)
TARGET = $(shell uname -m)-apple-macosx14.0
GHOSTTY_SRC ?= .build/ghostty-src
GHOSTTY_COMMIT = 83fb95624b0439ee660c2679b43b38c8b63769cd
GHOSTTY_SLICE ?= $(GHOSTTY_SRC)/macos/GhosttyKit.xcframework/macos-$(shell uname -m)
GHOSTTY_RESOURCES ?= $(abspath $(GHOSTTY_SRC)/zig-out/share/ghostty)
GHOSTTY_PROBE = Experiments/GhosttySurface/main.swift

build: $(APP)/Contents/MacOS/kajo

$(APP)/Contents/MacOS/kajo: $(SOURCES) Info.plist Makefile
	mkdir -p $(APP)/Contents/MacOS
	cp Info.plist $(APP)/Contents/Info.plist
	xcrun swiftc -target $(TARGET) -warnings-as-errors -O $(SOURCES) -o $@
	codesign --force --sign - $(APP)

run: build
	open $(APP)

test: .build/kajo-tests
	.build/kajo-tests

test-core: .build/kajo-tests
	.build/kajo-tests --core-only

test-desktop: build .build/kajo-tests
	.build/kajo-tests --desktop $(APP)/Contents/MacOS/kajo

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

.build/kajo-tests: Sources/Instrument.swift Sources/Transport.swift Tests/main.swift Makefile
	mkdir -p .build
	xcrun swiftc -target $(TARGET) -warnings-as-errors Sources/Instrument.swift Sources/Transport.swift Tests/main.swift -o .build/kajo-tests
