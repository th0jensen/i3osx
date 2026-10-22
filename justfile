set shell := ["sh", "-eu", "-c"]

label := "com.th0jensen.i3osx"
home := env("HOME")
app_support := home + "/Library/Application Support/i3osx"
bin := app_support + "/i3osx"
staged_bin := app_support + "/.i3osx.installing"
plist := home + "/Library/LaunchAgents/" + label + ".plist"
staged_plist := home + "/Library/LaunchAgents/." + label + ".installing.plist"
uid := `id -u`
sign_identity := env("SIGN_IDENTITY", "Apple Development: Thomas Jensen (WT7J7P6YLX)")

# Show available recipes.
default:
    @just --list

# Build the exact release artifact used by install.
build:
    cargo build --release --locked

# Exercise drawing and server movement using only this process's invisible panels.
render-smoke: build
    #!/bin/sh
    set -eu
    probe_dir=$(mktemp -d)
    trap 'rm -rf "$probe_dir"' EXIT HUP INT TERM
    cp target/release/i3osx "$probe_dir/i3osx-render-probe"
    cmp -s target/release/i3osx "$probe_dir/i3osx-render-probe"
    "$probe_dir/i3osx-render-probe" --render-smoke

# Run the regression suite.
test:
    cargo test --locked

# Run static checks and tests without installing anything.
check:
    cargo fmt --all -- --check
    cargo test --locked
    cargo build --locked
    cargo build --release --locked

# Build, replace only installed artifacts, and prove the new LaunchAgent runs the installed binary.
install: build
    #!/bin/sh
    set -eu

    # Signing can fail because a certificate expired or a keychain is unavailable.
    # Prepare and verify first so such failures leave the running service intact.
    mkdir -p "{{ app_support }}" "{{ home }}/Library/LaunchAgents"
    install -m 755 target/release/i3osx "{{ staged_bin }}"
    cmp -s target/release/i3osx "{{ staged_bin }}" || {
        echo "installed binary does not match the release artifact" >&2
        exit 1
    }
    codesign --force --sign "{{ sign_identity }}" --identifier "{{ label }}" "{{ staged_bin }}"
    codesign --verify --strict --verbose=2 "{{ staged_bin }}"
    preflight_dir=$(mktemp -d)
    trap 'rm -rf "$preflight_dir"' EXIT HUP INT TERM
    cp "{{ staged_bin }}" "$preflight_dir/i3osx-render-probe"
    cmp -s "{{ staged_bin }}" "$preflight_dir/i3osx-render-probe"
    codesign --verify --strict "$preflight_dir/i3osx-render-probe"
    "$preflight_dir/i3osx-render-probe" --render-smoke

    launchctl bootout "gui/{{ uid }}/{{ label }}" 2>/dev/null || \
        launchctl bootout "gui/{{ uid }}" "{{ plist }}" 2>/dev/null || true
    pkill -x spacebar 2>/dev/null || true
    pkill -x i3osx 2>/dev/null || true

    attempt=0
    while launchctl print "gui/{{ uid }}/{{ label }}" >/dev/null 2>&1 || \
          pgrep -x i3osx >/dev/null 2>&1; do
        attempt=$((attempt + 1))
        if [ "$attempt" -ge 50 ]; then
            echo "refusing to install while the previous i3osx process is still running" >&2
            exit 1
        fi
        sleep 0.02
    done

    mv -f "{{ staged_bin }}" "{{ bin }}"

    cat > "{{ staged_plist }}" <<'PLIST'
    <?xml version="1.0" encoding="UTF-8"?>
    <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
    <plist version="1.0">
    <dict>
      <key>Label</key>
      <string>{{ label }}</string>
      <key>ProgramArguments</key>
      <array>
        <string>{{ bin }}</string>
      </array>
      <key>RunAtLoad</key>
      <true/>
      <key>StandardOutPath</key>
      <string>/tmp/i3osx.out.log</string>
      <key>StandardErrorPath</key>
      <string>/tmp/i3osx.err.log</string>
    </dict>
    </plist>
    PLIST
    plutil -lint "{{ staged_plist }}" >/dev/null
    mv -f "{{ staged_plist }}" "{{ plist }}"

    launchctl bootstrap "gui/{{ uid }}" "{{ plist }}"
    launchctl enable "gui/{{ uid }}/{{ label }}"
    launchctl kickstart -k "gui/{{ uid }}/{{ label }}"

    attempt=0
    while ! pgrep -x i3osx >/dev/null 2>&1; do
        attempt=$((attempt + 1))
        if [ "$attempt" -ge 50 ]; then
            echo "the newly installed i3osx process did not start" >&2
            launchctl print "gui/{{ uid }}/{{ label }}" >&2 || true
            exit 1
        fi
        sleep 0.02
    done

    running_pid=$(pgrep -n -x i3osx)
    running_command=$(ps -p "$running_pid" -o command=)
    case "$running_command" in
        "{{ bin }}"*) ;;
        *)
            echo "pid $running_pid is not running the installed binary: $running_command" >&2
            exit 1
            ;;
    esac

    sleep 1
    kill -0 "$running_pid" || {
        echo "the installed process exited during startup; see just logs" >&2
        exit 1
    }

    echo "installed and running {{ bin }} (pid $running_pid)"

# Remove installed executable/service files while preserving config.toml and state.json.
uninstall:
    #!/bin/sh
    set -eu
    launchctl bootout "gui/{{ uid }}/{{ label }}" 2>/dev/null || \
        launchctl bootout "gui/{{ uid }}" "{{ plist }}" 2>/dev/null || true
    pkill -x spacebar 2>/dev/null || true
    pkill -x i3osx 2>/dev/null || true
    rm -f "{{ plist }}" "{{ staged_plist }}" "{{ bin }}" "{{ staged_bin }}"

restart:
    launchctl kickstart -k "gui/{{ uid }}/{{ label }}"

stop:
    #!/bin/sh
    launchctl bootout "gui/{{ uid }}/{{ label }}" 2>/dev/null || \
        launchctl bootout "gui/{{ uid }}" "{{ plist }}" 2>/dev/null || true
    pkill -x spacebar 2>/dev/null || true
    pkill -x i3osx 2>/dev/null || true

status:
    launchctl print "gui/{{ uid }}/{{ label }}"

# Check the installed identity, configuration, AX inventory and offscreen title drawing.
# This does not click, focus, drag, resize, or restart any user application.
smoke:
    #!/bin/sh
    set -eu
    launchctl print "gui/{{ uid }}/{{ label }}" >/dev/null
    codesign --verify --strict --verbose=2 "{{ bin }}"
    running_pid=$(pgrep -n -x i3osx)
    running_command=$(ps -p "$running_pid" -o command=)
    case "$running_command" in
        "{{ bin }}"*) ;;
        *) echo "running process is not the installed binary: $running_command" >&2; exit 1 ;;
    esac
    # Isolate AppKit's diagnostic process from the running service identity/path.
    # The copy retains the exact installed bytes and code-signing identity.
    probe_dir=$(mktemp -d)
    trap 'rm -rf "$probe_dir"' EXIT HUP INT TERM
    cp "{{ bin }}" "$probe_dir/i3osx-smoke-probe"
    cmp -s "{{ bin }}" "$probe_dir/i3osx-smoke-probe"
    codesign --verify --strict "$probe_dir/i3osx-smoke-probe"
    "$probe_dir/i3osx-smoke-probe" --smoke-check
    kill -0 "$running_pid"
    echo "smoke: LaunchAgent pid $running_pid remains running from the installed path"

logs:
    #!/bin/sh
    printf '%s\n' '--- stdout ---'
    cat /tmp/i3osx.out.log 2>/dev/null || true
    printf '\n%s\n' '--- stderr ---'
    cat /tmp/i3osx.err.log 2>/dev/null || true

reset-accessibility:
    #!/bin/sh
    launchctl bootout "gui/{{ uid }}/{{ label }}" 2>/dev/null || \
        launchctl bootout "gui/{{ uid }}" "{{ plist }}" 2>/dev/null || true
    pkill -x spacebar 2>/dev/null || true
    pkill -x i3osx 2>/dev/null || true
    tccutil reset Accessibility

# Compatibility alias for the old misspelling.
reset-accessbility: reset-accessibility
