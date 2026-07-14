LABEL := com.th0jensen.i3osx
APP_SUPPORT := $(HOME)/Library/Application Support/i3osx
BIN := $(APP_SUPPORT)/i3osx
PLIST := $(HOME)/Library/LaunchAgents/$(LABEL).plist
UID := $(shell id -u)
SIGN_IDENTITY ?= 5143CF68B6936EB61E44A9EA35E66F6FB26E6413

.PHONY: build install uninstall restart stop status logs reset-accessibility reset-accessbility

build:
	cargo build --release

install: build
	launchctl bootout gui/$(UID) "$(PLIST)" 2>/dev/null || true
	pkill -x spacebar 2>/dev/null || true
	pkill -x i3osx 2>/dev/null || true
	mkdir -p "$(APP_SUPPORT)" "$(HOME)/Library/LaunchAgents"
	install -m 755 target/release/i3osx "$(BIN)"
	codesign --force --sign "$(SIGN_IDENTITY)" --identifier "$(LABEL)" "$(BIN)"
	codesign --verify --strict --verbose=2 "$(BIN)"
	printf '%s\n' \
		'<?xml version="1.0" encoding="UTF-8"?>' \
		'<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
		'<plist version="1.0">' \
		'<dict>' \
		'  <key>Label</key>' \
		'  <string>$(LABEL)</string>' \
		'  <key>ProgramArguments</key>' \
		'  <array>' \
		'    <string>$(BIN)</string>' \
		'  </array>' \
		'  <key>RunAtLoad</key>' \
		'  <true/>' \
		'  <key>StandardOutPath</key>' \
		'  <string>/tmp/i3osx.out.log</string>' \
		'  <key>StandardErrorPath</key>' \
		'  <string>/tmp/i3osx.err.log</string>' \
		'</dict>' \
		'</plist>' > "$(PLIST)"
	launchctl bootstrap gui/$(UID) "$(PLIST)"
	launchctl enable gui/$(UID)/$(LABEL)
	launchctl kickstart -k gui/$(UID)/$(LABEL)

uninstall:
	launchctl bootout gui/$(UID) "$(PLIST)" 2>/dev/null || true
	pkill -x spacebar 2>/dev/null || true
	pkill -x i3osx 2>/dev/null || true
	rm -f "$(PLIST)" "$(BIN)"

restart:
	launchctl kickstart -k gui/$(UID)/$(LABEL)

stop:
	launchctl bootout gui/$(UID) "$(PLIST)" 2>/dev/null || true
	pkill -x spacebar 2>/dev/null || true
	pkill -x i3osx 2>/dev/null || true

status:
	launchctl print gui/$(UID)/$(LABEL)

logs:
	printf '%s\n' '--- stdout ---'
	cat /tmp/i3osx.out.log 2>/dev/null || true
	printf '\n%s\n' '--- stderr ---'
	cat /tmp/i3osx.err.log 2>/dev/null || true

reset-accessibility:
	launchctl bootout gui/$(UID) "$(PLIST)" 2>/dev/null || true
	pkill -x spacebar 2>/dev/null || true
	pkill -x i3osx 2>/dev/null || true
	tccutil reset Accessibility

reset-accessbility: reset-accessibility
