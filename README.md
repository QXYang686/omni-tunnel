# omni-tunnel

An SSH client and tunnel manager with a CLI (`omni-tunnel`) and a desktop tray
application (`omni-tunnel-gui`). It supports private-key, ssh-agent, and
password authentication, jump hosts, TCP/proxy/web forwarding, agent
forwarding, watchdog keepalive, profiles, and SFTP.

> **Security warning:** omni-tunnel is early-stage software. It does **not**
> verify SSH host keys, so connections are vulnerable to man-in-the-middle
> attacks, and it stores profile passwords in plaintext. Do not use it for
> sensitive hosts or on untrusted networks. See [Security](#security).

## Build

```sh
cargo build --release
cargo run -p omni-tunnel-ui-egui --bin omni-tunnel-gui
```

## CLI

```sh
# Hold a connection open
omni-tunnel -i ~/.ssh/id_ed25519 alice@example.com

# Password authentication and a jump host
omni-tunnel --password secret -J alice@jump.example.com:22 alice@example.com

# Commands
omni-tunnel alice@example.com exec uname -a
omni-tunnel alice@example.com shell
omni-tunnel alice@example.com agent -A
omni-tunnel alice@example.com forward -L 9000:127.0.0.1:9001 -R socks5://127.0.0.1:1081
omni-tunnel alice@example.com watchdog --interval 5 --count 3
omni-tunnel alice@example.com sftp put ./file /tmp/file
omni-tunnel profile -c config.toml
```

Global options are `-i/--identity-file`, `--password`, `-J/--jump`,
`-p/--port`, `-l/--login-name`, and `-v/--verbose`. The destination
`[USER@]HOST` is required unless a profile provides it.

Forward rules use `[bind:]port:host:hostport`, `socks5://[bind:]port`,
`http://[bind:]port`, or `web://[bind:]port`. `forward`, `agent`, `watchdog`,
`profile`, and idle connections reconnect with exponential backoff from 1s to
30s.

Authentication tries `identity_file` keys first, then `--password`; if neither
is configured it uses the ssh-agent when available. Passphrase-protected keys
are not supported, and SSH host keys are not verified.

## Profiles

Profiles are TOML files; see [config.example.toml](config.example.toml) and
[profiles.example.toml](profiles.example.toml). A profile source can be:

- a single profile file
- a directory of direct `*.toml` files, sorted by filename
- a manifest listing profiles with `name` and `path`

`profile -c PATH` runs a profile. `connection.agent` selects the agent used
for connection authentication (`true`/`false` or a socket/pipe path); the
`agent` task controls the agent forwarded to the remote host.

`agent` and `watchdog` tasks use an omni-tunnel helper binary already installed
on the remote host at `$HOME/.local/bin/omni-tunnel`. The binary is not uploaded
automatically.

## Desktop application

`omni-tunnel-gui` is a native egui/eframe tray application.

- `Profiles source`: choose a profile file, directory, or manifest; reload;
  create and edit profiles in a form; start or stop each profile.
- `Global view`: shows the forwarding and proxy topology of active profiles.
- `Logs`: structured logs with level/text filters, copy, follow, and runtime
  log level.
- Tray menu: show the window, start/stop profiles or all profiles, toggle start
  at login, and quit. Closing the window hides it to the tray.

The profile source defaults to `config.toml`; `OMNI_TUNNEL_CONFIG` overrides
the saved source. Settings live in `$XDG_CONFIG_HOME/omni-tunnel/gui.toml`
(falling back to `~/.config/omni-tunnel/gui.toml`, or
`%APPDATA%\omni-tunnel\gui.toml` on Windows). Active profiles are restarted on
the next launch.

The graphical editor validates profiles before writing TOML and does not
preserve comments in hand-edited files. On Linux the tray uses
StatusNotifierItem/KSNI; GNOME requires the AppIndicator extension.

## Workspace

- `omni-tunnel-core`: SSH, forwarding, profiles, runtime, SFTP
- `omni-tunnel-app`: UI-agnostic state, controller, and profile sources
- `omni-tunnel-ui-egui`: egui/eframe desktop application and tray
- `omni-tunnel-cli`: the `omni-tunnel` command-line binary

## Packaging

```sh
./scripts/package.sh aarch64-apple-darwin
./scripts/package.sh x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
./scripts/package.sh x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm
```

With no arguments, the script packages `aarch64-apple-darwin` on macOS, both
Linux targets on Linux, and both Windows targets elsewhere. Each target produces
CLI and GUI archives plus `.sha256` files in `dist/`.

Cross-compilation requires `cargo-zigbuild`, `zig`, the Rust targets, and `zip`
for Windows; `x86_64-pc-windows-gnu` also requires `nasm`. macOS packages need
a macOS SDK (`~/.cache/omni-tunnel/macos-sdk/MacOSX*.sdk` or `SDKROOT`).
Archives are unsigned and not notarized.

## Security

- **SSH host keys are not verified.** Any machine on the network path can
  impersonate the remote host, including jump hosts. Commands, forwarded
  traffic, and agent forwarding are exposed to interception. Use only where
  the network path is trusted, and prefer OpenSSH for sensitive connections.
- **Password handling.** `--password` is visible to other local processes and
  is saved in shell history. Profiles store passwords as plaintext TOML and
  are written with the default file permissions for your umask. Prefer private
  keys or ssh-agent, and do not commit real profile files to version control.
- **Forwarding listeners.** Rules default to `127.0.0.1`. Binding a rule to
  `*` or another non-loopback address exposes unauthenticated TCP, SOCKS5,
  HTTP, and web listeners to other machines. Restrict such binds to trusted
  interfaces and use a firewall.
- **Agent forwarding.** While an `agent` task is active, the remote host can
  use the identities you expose through the local SSH agent. Only forward to
  hosts you trust, and expose only the keys that host needs.
- **Remote helper.** `agent` and `watchdog` tasks execute
  `$HOME/.local/bin/omni-tunnel` on the remote host. The binary is not uploaded
  or verified by omni-tunnel, so make sure that path contains the binary you
  expect.
- **Unsigned release artifacts.** Release archives are unsigned and not
  notarized. Check the published SHA-256 checksums and build from source when
  provenance matters.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
