<p align="center">
  <img src="assets/resona-icon.svg" width="88" alt="Resona">
</p>

<h1 align="center">Resona</h1>

<p align="center">A local-first desktop audio player built for focused listening.</p>

<p align="center">
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="https://github.com/Leovikii/Resona/releases">Download</a> ·
  <a href="docs/GUIDE.md">Documentation</a>
</p>

## Highlights

- Local MP3, WAV and FLAC playback with playlists and timed lyrics
- Windows SMTC, taskbar controls, tray controls and desktop lyrics
- Arch / KDE Wayland always-on-top desktop lyrics and MPRIS media controls
- Lossless WAV-to-FLAC compression with FFmpeg (verified download on Windows, system package on Linux)
- Local SQLite data; no account, telemetry or cloud library

## Install

### Windows x64

Download the `.exe` NSIS installer from [GitHub Releases](https://github.com/Leovikii/Resona/releases). Preview versions are marked **Pre-release**. The installer is not Authenticode-signed, so Windows may show a SmartScreen prompt. Compare PowerShell’s `Get-FileHash <installer-path> -Algorithm SHA256` output with SHA-256 on the official release page; in-app updates use Tauri signature verification.

### Arch Linux x86_64 · Wayland

Download the [latest stable Arch package](https://github.com/Leovikii/Resona/releases/latest). Substitute the downloaded filename below. Compare the hash with the SHA-256 section on the release page before running Pacman.

```bash
sha256sum ./resona-0.3.2-1-x86_64.pkg.tar.zst
sudo pacman -U ./resona-0.3.2-1-x86_64.pkg.tar.zst
```

The package registers MP3/WAV/FLAC opening. Future in-app updates download and verify the package, show the transaction, and request Polkit authorization for Pacman. The application restarts automatically after a successful installation. Remove with `sudo pacman -R resona`; user data and audio remain. Preview and stable releases share the `resona` package name. If an old test package is installed, remove it before installing this package; no automatic package-name migration is provided.

Pacman keeps your system signature policy. In-app updates separately verify the Tauri signature in the manifest. A graphical Polkit agent is required. Linux uses system FFmpeg for compression. KDE Plasma is the tested desktop; other distributions, X11 and ARM are outside the current scope. See the [Linux guide](docs/GUIDE.md#arch-linux--kde-wayland).

## Development

```bash
npm ci
npm run tauri dev
```

For Arch Linux dependencies and build commands, see the [Linux guide](docs/GUIDE.md#arch-linux--kde-wayland).

See [the development guide](docs/GUIDE.md). Resona is licensed under [GPL-3.0-only](LICENSE).
