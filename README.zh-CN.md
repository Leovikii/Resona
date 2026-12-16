<p align="center">
  <img src="assets/resona-icon.svg" width="88" alt="Resona">
</p>

<h1 align="center">Resona</h1>

<p align="center">专注聆听的本地优先桌面音频播放器。</p>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="https://github.com/Leovikii/Resona/releases">下载</a> ·
  <a href="docs/GUIDE.md">项目文档</a>
</p>

## 特色

- 本地 MP3、WAV、FLAC 播放，支持播放列表和同步歌词
- Windows SMTC、任务栏控件、托盘控制和桌面歌词
- Arch / KDE Wayland 置顶桌面歌词与 MPRIS 媒体控制
- FFmpeg 无损 WAV 转 FLAC 压缩：Windows 按需下载校验，Linux 使用系统包
- SQLite 本地数据，无账号、无遥测、无云端媒体库

## 安装

### Windows x64

从 [GitHub Releases](https://github.com/Leovikii/Resona/releases) 下载 `.exe` NSIS 安装包；预览版标记为 **Pre-release**。安装包尚未使用 Authenticode，Windows 可能显示 SmartScreen 提示。请用 PowerShell 的 `Get-FileHash <安装包路径> -Algorithm SHA256` 与发布页的 SHA-256 对照；应用内更新使用 Tauri 签名验证。

### Arch Linux x86_64 · Wayland

从 [最新正式版](https://github.com/Leovikii/Resona/releases/latest) 下载 Arch 包。将下方文件名替换为实际包名，先核对发布页折叠区的 SHA-256，匹配后再安装。

```bash
sha256sum ./resona-0.3.2-1-x86_64.pkg.tar.zst
sudo pacman -U ./resona-0.3.2-1-x86_64.pkg.tar.zst
```

安装会注册 MP3/WAV/FLAC 的桌面“打开方式”。后续在应用内检查更新、下载验签并确认安装预览，经 Polkit 授权后由 Pacman 安装，成功后自动重启。卸载使用 `sudo pacman -R resona`，保留用户数据与音频。预览和正式版统一使用 `resona` 包名。测试环境如已安装旧包，先卸载再安装，不提供包名自动迁移。

应用遵守系统签名策略，应用内更新另行校验清单中的 Tauri 签名；需要图形 Polkit 授权代理。压缩继续使用系统 FFmpeg。当前桌面范围为 KDE Plasma，其他发行版、X11 和 ARM 暂不支持，详见 [Linux 指南](docs/GUIDE.md#arch-linux--kde-wayland)。

## 开发

```bash
npm ci
npm run tauri dev
```

详见[开发准则](docs/GUIDE.md)。Resona 使用 [GPL-3.0-only](LICENSE) 许可证。

Arch Linux 的依赖与构建命令见 [Linux 指南](docs/GUIDE.md#arch-linux--kde-wayland)。
