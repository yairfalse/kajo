.PHONY: build run test test-core test-desktop
.DELETE_ON_ERROR:

APP = .build/Kajo.app
SOURCES = $(wildcard Sources/*.swift)
TARGET = $(shell uname -m)-apple-macosx14.0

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

.build/kajo-tests: Sources/Instrument.swift Sources/Transport.swift Tests/main.swift Makefile
	mkdir -p .build
	xcrun swiftc -target $(TARGET) -warnings-as-errors Sources/Instrument.swift Sources/Transport.swift Tests/main.swift -o .build/kajo-tests
