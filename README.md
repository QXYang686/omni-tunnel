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

## Packaging

```sh
./scripts/package.sh aarch64-apple-darwin
./scripts/package.sh x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
./scripts/package.sh x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm
```

`package.sh` takes one or more Rust target triples and creates one archive per
target. With no arguments it packages the current platform: Apple Silicon on
macOS, both Linux targets on Linux, and both Windows targets elsewhere.

The macOS ARM64 package is written as:

```text
dist/omni-tunnel-v<version>-aarch64-apple-darwin.tar.gz
dist/omni-tunnel-v<version>-aarch64-apple-darwin.tar.gz.sha256
```

On macOS it uses the native SDK. On other hosts it requires
`cargo-zigbuild`, `zig`, and the `aarch64-apple-darwin` Rust target.

The supported Windows targets are:

```text
x86_64-pc-windows-gnu        -> Windows x64
aarch64-pc-windows-gnullvm   -> Windows ARM64
```

Each Windows target produces a zip and checksum. Cross-compiling requires
`cargo-zigbuild`, `zig`, the Rust targets, and `zip`; building
`x86_64-pc-windows-gnu` additionally requires `nasm`.

The supported Linux targets are:

```text
x86_64-unknown-linux-gnu    -> Linux x64 (glibc)
aarch64-unknown-linux-gnu   -> Linux ARM64 (glibc)
```

Each Linux target produces a `.tar.gz` archive and checksum, and requires
`cargo-zigbuild`, `zig`, and the corresponding Rust targets.

The GitHub Actions workflow `.github/workflows/package.yml` runs the script
on `workflow_dispatch` and on `v*` tags, uploads all archives as artifacts, and
creates one release containing every archive for tags.
