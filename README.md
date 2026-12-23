<!-- @author kongweiguang -->

<div align="center">
  <img src="resources/icons/ghostdesk-256.png" width="112" height="112" alt="GhostDesk logo" />
  <h1>GhostDesk</h1>
  <p><strong>Control your computers from anywhere, over an end-to-end encrypted connection.</strong></p>
  <p>Native remote desktop written in Rust. No account needed.</p>
</div>

> **GhostDesk is a fork of [nnDesk](https://github.com/kongweiguang/nndesk) by [kongweiguang](https://github.com/kongweiguang).**
> The remote desktop engine and architecture come from that project. If you find GhostDesk useful, please give the original a star aswell.

![GhostDesk device page in the dark theme](docs/assets/readme/console-dark.png)

## What it does

- **Remote desktop**: view and control another computer, with view-only mode and multiple displays.
- **Quick connect**: share a ticket and a temporary PIN; no sign-up.
- **Nearby devices**: computers on the same network appear automatically.
- **File transfer, terminal and port forwarding**: built in.
- **Direct first**: computers connect straight to each other when they can, and fall back to an encrypted relay when they can't. A relay never sees your screen, input or files.
- **Linux login screen**: reach a computer before anybody signed in, with an optional system service.
- **Your own relay**: point the app at a self-hosted [iroh relay](https://github.com/n0-computer/iroh) when the free ones are too slow.

## What this fork changes

- English interface and code comments
- New name, icon and neon theme, with light and dark versions
- Layout fixes for small windows and for Linux window frames
- A limit on wrong PIN attempts that applies across all callers

GhostDesk uses its own network name, ticket prefix (`gd1:`) and data folder. **It can't connect to nnDesk**, so both computers must run GhostDesk.

<p align="center">
  <img src="docs/assets/readme/quick-connect.png" width="49%" alt="Quick connect page with a ticket and temporary PIN" />
  <img src="docs/assets/readme/console-light.png" width="49%" alt="Device page in the light theme" />
</p>

## Install

Get the file for your computer from the [Releases page](https://github.com/SAADAT-Abu/GhostDesktop/releases):

- **Fedora**: the `.rpm`, then `sudo dnf install ./GhostDesk-*.rpm`
- **Ubuntu 22.04 or later**: the `.deb`, then `sudo apt install ./GhostDesk-*.deb`
- **Other Linux**: the `.AppImage`. Login screen access needs one of the packages above.
- **macOS 13 or later**: the `.dmg` for Apple Silicon (`aarch64`) or Intel (`x86_64`)
- **Windows**: the `setup.exe`

The Windows and macOS files are not signed by a registered developer, so the system warns you the first time you open them.

## Build and run

There are no ready-made downloads yet, so build it from source. You need [Rust](https://rustup.rs); the right version is picked up from `rust-toolchain.toml`. Linux also needs the development packages listed in [ci.yml](.github/workflows/ci.yml). On Intel and AMD computers also install [`nasm`](https://www.nasm.us): without it, software video is about three times slower. If you add it after a first build, run `cargo clean --release -p openh264-sys2` once.

```bash
git clone https://github.com/SAADAT-Abu/GhostDesktop.git
cd GhostDesktop
cargo run --release -p ghostdesk-desktop
```

The first build can take 20 minutes or more.

To run only the background host, without a window:

```bash
cargo run --release -p ghostdesk-host -- --run-console
```

## Connect two computers

1. Start GhostDesk on both.
2. On the computer you want to control, open **Quick connect** and choose **Copy share invite**.
3. On the other one, paste the invite and choose **Connect**.

### Use your own relay

1. Run `iroh-relay` 1.5 on a server with a domain name and a TLS certificate. Open TCP 443 and UDP 7842.
2. On both computers, go to **Settings → Network → Self-hosted private relay**, paste the relay's `https://` address and choose **Apply address**.
3. Copy a new invite. Old ones still point to the previous relay.

### Reach the Linux login screen

The app itself only runs after somebody signed in. To connect earlier, for example after a restart, install the system service on the computer you want to control:

1. Build both programs: `cargo build --release -p ghostdesk-desktop -p ghostdesk-host`
2. In the app, open **Settings → Security** and save an unattended password of at least 10 characters.
3. Turn on **Login screen access** and confirm with your administrator password.
4. Choose **Copy ticket**, and use it with the unattended password on the other computer. The ticket stays the same.

Without the app, for example on a server, use the terminal instead:

```bash
sudo target/release/ghostdesk-host --install-service
```

Add `--relay-url https://relay.example` if you use your own relay. The command asks for the password and prints the ticket.

- The service shows the screen and takes keyboard and mouse input. Files, terminal, port forwarding, clipboard and sound are switched off in it, because it runs with administrator rights.
- It keeps working after sign-in. The app on the same computer is a separate device with its own ticket.
- An encrypted disk asks for its password before any service starts, so that screen can't be reached.
- To update the service, run the terminal command again and press Enter to keep the password. Turning it off in the app, or `sudo ghostdesk-host --uninstall-service`, removes it with its password and ticket.

## Platforms

| Platform | State |
| --- | --- |
| Linux (X11 and Wayland) | Used to develop this fork. Video is encoded and decoded in software. |
| Windows 10/11 | Code from nnDesk, with hardware video. Not yet tested in this fork. |
| macOS 13 or later | Code from nnDesk, with hardware video. Not yet tested in this fork. |

## How it is built

![GhostDesk media pipeline and crate layout](docs/assets/readme/architecture.svg)

The project rules are in [AGENTS.md](AGENTS.md) and the design rules in [design.md](design.md). Run every check with:

```bash
cargo xtask ci
```

Settings and saved devices are kept in `~/.ghostdesk` (`~/.ghostdesk-dev` for debug builds).

## Credits

- [**nnDesk**](https://github.com/kongweiguang/nndesk) by [kongweiguang](https://github.com/kongweiguang) and its contributors: the original project
- [Iroh](https://github.com/n0-computer/iroh): peer-to-peer connections
- [GPUI](https://www.gpui.rs): the interface framework

## License

[GPL-3.0-or-later](LICENSE), the same as nnDesk.
