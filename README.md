# omni-tunnel

A minimal SSH client that authenticates with a private key and keeps the
connection open without opening any channels. It does not verify host keys,
support encrypted private keys, or check private key permissions.

## Usage

```sh
omni-tunnel -i ~/.ssh/id_ed25519 -p 22 -l alice example.com
omni-tunnel -i ~/.ssh/id_ed25519 alice@example.com
```

- `-i`: private key file (required; must not be passphrase-protected)
- `-p`: SSH port (default `22`)
- `-l`: login name, overrides `USER` in `USER@HOST`
- `[USER@]HOST`: destination; a login name is required from either `-l` or `USER@`

After authentication succeeds the connection is held open until Ctrl-C or the
server closes it.

Long-lived modes (`forward`, `agent`, `watchdog`, `profile`, and idle
connections) automatically reconnect after the SSH connection is lost, using
exponential backoff from 1 second up to 30 seconds. Press Ctrl-C during a retry
to exit.

### Local ssh-agent

`agent -A` exposes identities from the local ssh-agent. Without a value it
uses the platform default: `SSH_AUTH_SOCK` on Unix, and the OpenSSH agent named
pipe (or `SSH_AUTH_SOCK` when set) on Windows. Pass a socket file or named pipe
to use a specific endpoint:

```sh
omni-tunnel -i key user@host agent -A /path/to/ssh-agent.sock
omni-tunnel -i key user@host agent -A '\\.\pipe\openssh-ssh-agent'
```

In profiles, `agent = true` uses the platform default and
`agent = "/path/to/agent.sock"` uses a specific Unix socket or Windows named
pipe.

Forwarded identities keep the comments reported by the local ssh-agent.
Identities loaded from `identity_file` use the key's embedded comment, the
matching `.pub` file's comment, or the key file name; if an agent supplies no
comment, a short fingerprint-based label is generated so `ssh-add -L` always
shows a distinguishable name.

### Connection authentication agent

When no `identity_file` or `password` is configured, connection
authentication uses the platform's default ssh-agent: `SSH_AUTH_SOCK` on Unix,
and the OpenSSH agent named pipe (or `SSH_AUTH_SOCK` when set) on Windows. In
profiles, the agent used for authentication can also be selected explicitly:

```toml
[connection]
agent = "/path/to/ssh-agent.sock"
```

`agent = true` uses the platform default, `agent = false` disables agent
authentication, and a path selects a specific Unix socket or Windows named
pipe. This is separate from the `agent` task setting, which controls the local
agent forwarded to the remote host.

### Remote helper

`agent` and `watchdog` use an omni-tunnel helper binary already installed at
`$HOME/.local/bin/omni-tunnel` on the remote host. The binary is not uploaded and
there is no path option. It must be built for the remote platform and provides
the hidden `internal watchdog` and `internal agent-setup` modes.

## Desktop tray application

The workspace contains a native, WebView-free desktop application built with
`egui`/`eframe` and the system tray:

```sh
cargo run -p omni-tunnel-ui-egui --bin omni-tunnel-gui
```

The application uses the single-profile format described in
[config.example.toml](config.example.toml). It loads `config.toml` from the
current working directory by default; set `OMNI_TUNNEL_CONFIG` to use another
path. The window's Profiles field accepts the same path.

The profile source path can be any of the following:

- A single profile TOML file, which preserves the original behavior. The
  profile name is the file stem.
- A directory. The application scans the direct `*.toml` files in that
  directory, sorts them by filename, and shows one profile per file. It does
  not recurse into subdirectories.
- A manifest TOML file that lists profiles:

  ```toml
  [[profiles]]
  name = "work"
  path = "work.toml"

  [[profiles]]
  name = "home"
  path = "/absolute/path/home.toml"
  ```

  Relative paths in a manifest are resolved against the directory containing
  the manifest; absolute paths and paths beginning with `~` are also accepted.
  `name` is optional and defaults to the target file's stem. See
  [profiles.example.toml](profiles.example.toml) for a commented example.

The `File...` and `Folder...` buttons next to the Profiles field open the
native picker for a profile/manifest file or a profile directory. The last
successfully loaded source is remembered across launches and used when
`OMNI_TUNNEL_CONFIG` is not set. It is stored in
`$XDG_CONFIG_HOME/omni-tunnel/gui.toml` (falling back to
`~/.config/omni-tunnel/gui.toml`, or `%APPDATA%\omni-tunnel\gui.toml` on
Windows).

The on/off state of each profile is persisted in the same settings file.
Profiles that were active when the application exited are started again on
the next launch (including tray-only launches).

The default window is a global forwarding and proxy view. It gathers open
flows from active profiles and draws them across a local-host card, the jump
hosts they traverse, and target-host cards. Endpoints on the local or target
host stay inside their card; destinations beyond a host are drawn outside the
card. Line styles encode the protocol (`tcp` solid, `socks` dashed, `http`
dotted, `web` dash-dot), while line colors distinguish individual connections.
Shared jump hosts are drawn once.

Profile source configuration and the profile list live on the `Profiles source`
page, alongside the file picker buttons. Logs have their own `Logs` page,
which renders structured tracing events with time, level, target, span, and
field context. The page supports level and text filtering, copying the
filtered output, tailing, and changing the tracing capture level at runtime.
The interface and the topology view follow the system light/dark theme. The
GUI enables eframe's native `system_fonts` provider; missing glyphs are
resolved through the operating system's font fallback (DirectWrite, CoreText,
or fontconfig), so localized system messages and other scripts render without
hard-coded language-specific font paths.

Each profile row has an `Edit` button that opens a graphical profile editor.
The `New profile` button creates a new profile file in a directory or manifest
source; a single-file source contains only one profile and cannot add another.
The editor provides form fields for the connection (`host`, `user`, `port`,
identity files, password, jump hosts, and agent) and for adding, removing, and
editing `exec`, `shell`, `agent`, `forward`, and `watchdog` tasks. Saving
validates the profile with the same parser the runtime uses before writing the
TOML file. Saving a profile that is currently running restarts it so the new
configuration takes effect. Comments in hand-written profile files are not
preserved when the graphical editor rewrites them.

The window lists every discovered profile and can start and stop each profile
individually. In the tray menu, each profile has its own check item: it is
checked while that profile is running, and clicking it toggles that profile.
The tray menu also provides Start all / Stop all, showing the window, toggling
start at login, and quitting. Closing the window hides it to the tray, and
starting at login launches the app hidden in the tray instead of showing the
window.
On Linux the tray uses the StatusNotifierItem/KSNI backend; GNOME requires an
AppIndicator/StatusNotifierItem extension.

The desktop application is split into UI-agnostic crates so the view layer can
be replaced independently:

- `omni-tunnel-core`: SSH, forwarding, profile runtime, reconnect, SFTP
- `omni-tunnel-app`: headless state/controller, profile source resolution, and events
- `omni-tunnel-ui-egui`: the egui/eframe view, tray integration, and the `omni-tunnel-gui` binary
- `omni-tunnel-cli`: the `omni-tunnel` command-line binary

## Packaging

```sh
./scripts/package.sh aarch64-apple-darwin
./scripts/package.sh x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
./scripts/package.sh x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm

# Package every supported target from a Linux host.
./scripts/package.sh \
  aarch64-apple-darwin \
  x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm \
  x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
```

`package.sh` takes one or more Rust target triples and creates both the
command-line and desktop-tray archives for each target. With no arguments it
packages the current platform: Apple Silicon on macOS, both Linux targets on
Linux, and both Windows targets elsewhere.

The macOS ARM64 packages are written as:

```text
dist/omni-tunnel-v<version>-aarch64-apple-darwin.tar.gz
dist/omni-tunnel-v<version>-aarch64-apple-darwin.tar.gz.sha256
dist/omni-tunnel-gui-v<version>-aarch64-apple-darwin.tar.gz
dist/omni-tunnel-gui-v<version>-aarch64-apple-darwin.tar.gz.sha256
```

The GUI archive contains an `omni-tunnel-gui.app` application bundle. It is
not code-signed or notarized by this script.

On macOS it uses the native SDK. On other hosts it requires
`cargo-zigbuild`, `zig`, and the `aarch64-apple-darwin` Rust target. Packaging
the macOS GUI on a non-macOS host additionally requires a macOS SDK. Extract
it to `~/.cache/omni-tunnel/macos-sdk/MacOSX*.sdk` to be auto-detected, or set
`SDKROOT` (or `DEVELOPER_DIR`) explicitly.

The supported Windows targets are:

```text
x86_64-pc-windows-gnu        -> Windows x64
aarch64-pc-windows-gnullvm   -> Windows ARM64
```

Each Windows target produces a CLI zip and a GUI zip (portable
`omni-tunnel-gui.exe`) with checksums. Cross-compiling requires
`cargo-zigbuild`, `zig`, the Rust targets, and `zip`; building
`x86_64-pc-windows-gnu` additionally requires `nasm`. Windows installer
generation and code signing are not included.

The supported Linux targets are:

```text
x86_64-unknown-linux-gnu    -> Linux x64 (glibc)
aarch64-unknown-linux-gnu   -> Linux ARM64 (glibc)
```

Each Linux target produces a CLI `.tar.gz` and a GUI `.tar.gz` with checksums,
and requires `cargo-zigbuild`, `zig`, and the corresponding Rust targets. The
GUI archive contains the binary, a `.desktop` entry, and a PNG icon.

The GitHub Actions workflow `.github/workflows/package.yml` runs the script
on `workflow_dispatch` and on `v*` tags, uploads all archives as artifacts, and
creates one release containing every archive for tags.
