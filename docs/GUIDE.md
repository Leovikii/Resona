# Resona 开发总手册

本文件是 Resona 唯一的常驻开发文档（整合状态、架构、决策、双平台开发与 Agent 规范）。当前活动版本见 [0.3.2 开发方案与审计](plans/0.3.2-plan.md) 与 [0.3.2 开发与验收台账](plans/0.3.2-ledger.md)；历史 ADR 与旧发布说明保留在 Git 历史。

---

## 1. 当前状态与已知问题

最后更新：2026-12-16

- **当前版本**：`0.3.2` 已通过本机测试程序验收，发布状态以 GitHub Releases 为准。[发布说明](releases/0.3.2.md) · [验收与限制](plans/0.3.2-ledger.md)。基线为 [v0.3.1](https://github.com/Leovikii/Resona/releases/tag/v0.3.1)（`c672e1b`）。
- **发布收尾**：按 [R1 发布附件精简方案](plans/0.3.2-plan.md#r1-release-附件精简) 将流水线上传的附件从 10 个减至 4 个，保留 Windows、Arch 安装包及签名更新清单。发布正文提供直链、SHA-256 和对应版本源码与许可链接。本版不新增 DEB。
- **本版变化**：压缩核对源文件身份、时间和大小，按帧数验证 FLAC，跳过链接祖先。播放恢复绑定队列项，失败换队列同步活动歌单。轮询复用未变队列，歌词异步读取并适配 CUE，长列表保留当前摘要。主窗列表用 Ctrl+上下移动焦点，压缩树使用方向键。
- **构建与依赖**：声明 Rust 1.92，本机使用 1.97。暂留 Tauri 2.12.7 与 GTK 0.18，后续跟进 gtk-layer-shell 兼容性和 glib 0.18.5 公告。npm audit 全量与生产均为 0。Cargo OSV 复查仍有 9 个包版本命中，见台账。
- **0.3.1 基线行为**：启动仅使用 Local 数据目录，支持新建数据库与 schema v7，旧库不再自动迁移。非 v1 窗口几何回退默认尺寸。
- **实机复核修复**：启动样式外置至 `public/boot.css`，避免 Tauri 为内联样式添加 nonce 并阻止 Mantine 运行时主题。Mica 正文采用暗黑 18% 与亮白 72%。主窗方向键统一控制播放，文本编辑与模态窗口让行。桌面歌词保留无障碍标签，移除悬停提示。
- **任务栏与播放器复核**：Windows 任务栏预热一张 200px 封面，切歌时先渲染再替换，缩略图和实时预览分别应答。系统拒绝较大缩略图时尝试 96px 回退。原生播放状态与后台元数据读取解耦。主窗消费方向键后释放非编辑控件焦点，无封面图等比铺满。真实 SMB 和任务栏悬停效果待验。
- **外观与桌面歌词**：G7 取代 G2 的可选强调色，主色固定紫色，保留跟随系统、亮色、暗色。G8 将歌词字号、颜色、文字和背景透明度改为预设选单，默认 40 px、紫色、100%、20%。旧数值就近归档，非预设颜色回退紫色。
- **控件材质**：G9 统一输入框、选择框、默认按钮和分段控件。Mica 使用中性半透明底，实色和 KDE Blur 使用实色控件。菜单、下拉面板、弹窗和提示框均用不透明主题底色、细边与柔和阴影。
- **图标**：应用、音频文件和任务栏图标按描边外界调整正方形视口，保留原始 SVG 比例和必要的透明空间。标题栏使用 64 px 导出图，NSIS 图标按可用区域等比居中。运行 `node scripts/generate-windows-shell-icons.mjs --check` 校验。Windows 单文件 EXE 缺少配套资源时从嵌入内容恢复默认封面和任务栏图标至应用缓存。
- **收尾修复**：删除当前曲目后若下一首播放失败，保留队列变更并在快照中报告错误。停止时切换模式不预载。重新读取元数据时清除旧外置封面引用。Windows 先安装任务栏钩子再启用 DWM 预览。暗色下拉选项使用独立悬停底色和深色选中文字。
- **Linux 验收**：仅要求 WSL 的平台与交付测试、GitHub Actions 的 Arch 容器验证。Linux 实机和 KDE Wayland 桌面测试均为可选，不作为发布门槛。
- **本地验证**：前端 93 通过、4 跳过，WSL 15 通过，Rust 常规 177 通过，另跑 11 项音频与 FFmpeg 集成和 1 项双屏歌词测试。24 组布局和隔离 Release 三窗验证通过。缺 NFS 地址，远端 Windows 与 Arch CI 待目标提交。
- **开放已知问题**：
  - **多显示器与 DPI**：窗口几何按工作区归一化，仍需实机覆盖 100/125/150/200% 缩放、负坐标显示器、拔插副屏与最大化重启。
  - **Windows 文件选择对话框**：历史偶发阻塞、无稳定复现；保持单实例、正确 parent 与后台隔离。
  - **Windows 安装包签名**：暂无 Authenticode，首次安装可能提示 SmartScreen；安装请核对 Release 正文中的 SHA-256（应用内更新验证清单和包签名）。
  - **KDE Wayland 限制**：`native_window_controls_and_geometry` 在 KWin 窗口记忆下可能返回 `1080×719`；桌面歌词跨屏重绑定结束拖动，运行中显示器热拔插恢复及托盘宿主重启恢复暂不支持；模糊内收 1px 为兼容规避。
  - **网络文件映射**：NFS 列表持久化会话临时映射路径，会话结束后需重新选择；KIO 目录请求设 15s/20s 期限，不保证全部 FUSE stat/read 可立即中断。

---

## 2. 产品范围、架构与目录

### 产品范围与非目标
- **支持**：Windows 10/11 与 Arch Linux (KDE Wayland) 本地播放（MP3/WAV/FLAC 及同目录同名 CUE 逻辑音轨）、临时默认列表与持久化用户列表（含文件夹可折叠目录树）、按需元数据/封面/本地歌词（`.lrc`/`.srt`/`.vtt`）、独立桌面歌词窗口、PCM WAV → 无损 FLAC 压缩窗口（32-bit 量化至 24-bit）、窗口内快捷键、SMTC/MPRIS/任务栏/托盘与签名应用内更新。
- **非目标**：在线账号/串流/遥测、媒体库/最近播放/文件夹监视/全文搜索/标签编辑、非 PCM WAV 或有损转码、DSP/均衡器/Exclusive/第二播放引擎、移动端与 Web 版。

### 分层架构与核心决策
```text
React windows (main / desktop lyrics / audio compression)
    │ typed Tauri commands (camelCase DTO) + bounded polling (paused when hidden)
    ▼
Rust services (playback / playlists / media_import / metadata / lyrics /
               compression / ffmpeg_dependency / update / lifetime)
    ├─ persistence (SQLite schema v7 + atomic JSON preferences)
    ├─ playback engine (single RodioPlaybackEngine actor)
    └─ platform adapters (SMTC / MPRIS / taskbar / tray / layer-shell /
                          window_material / file_access / file_dialog / file_drop)
```

- **单引擎与权威状态**：全项目 `GPL-3.0-only`；仅实现 `RodioPlaybackEngine` 单引擎，不引入 mpv fallback；Rust 拥有业务状态权威，Tauri command 仅做薄 DTO 转换，React 不复制领域状态机。
- **列表与文件访问**：用户列表顺序即播放序列，持久化于 SQLite schema v7；默认列表仅存会话内。导入/打开/压缩/安装共用 `file_task_gate` 互斥，不跟符号链接/junction/reparse point；Linux 直调 XDG portal、NFS 经 KIO-FUSE 映射并由内置 QtCore/KIO re-exec 工作进程列目录（无独立 sidecar）。窗口内空格/方向键在播放 actor 基于实时状态计算，不注册全局快捷键。
- **元数据、封面、歌词与窗口**：`MetadataService` 有界缓存（4 曲 / 8 封面，上限 512px，内嵌 → `cover`/唯一图/小方图 → 占位图）+ 独立列表摘要批量路径；`NativePlaybackProjection` 低频推送到 SMTC/MPRIS/任务栏/托盘。歌词侧文件上限 8 MiB；桌面歌词为 Rust 管理的独立置顶/穿透窗口 + 原生解锁 helper。主/压缩窗口共享无边框自绘标题栏与 `geometryVersion: 1` 逻辑内容尺寸（Windows 11 Mica / KDE 模糊与柔和阴影 / 实色回退）。
- **压缩与更新**：`hound` 验 WAV 头、`lofty` 验 FLAC，1–4 worker 并行，不覆盖原子提交，仅提交成功后删源；关闭窗口时运行中批次继续并在终态后延迟清理。更新首帧后每进程静默检查一次更高 SemVer（`v<version>`），Minisign 验清单，Windows 走 Tauri updater，Arch 经受限临时包 + 图形 Polkit 授权固定 `pacman` 参数安装并自动重启。
- **故障隔离**：元数据、歌词、SMTC/MPRIS、任务栏、托盘、更新或材质失败均不得阻断本地播放。

### 目录与所有权
- `src/app/`（窗口壳与编排）、`src/windows/`（歌词/压缩窗口）、`src/features/`（领域 hook，禁止反向依赖 `app`）、`src/shared/`（`bridge`/`model`/`i18n`/`ui`/`utils`）。Mantine 仅在 `src/app` 与 `src/shared/ui` 直接导入，不建无行为包装层；桌面歌词不显示悬浮提示，其余悬浮提示统一用 `shared/ui/Hint`，设置页不设快捷键说明段。
- `src-tauri/src/`：`lib.rs` / `commands.rs`、领域服务模块、`playback/`、`ffmpeg_dependency/`、`platform/`（隔离所有 Win32/COM/GTK/Wayland 细节）。
- `packaging/arch/`、`scripts/`（构建/发布/前端测试）、`tests/`（fixture）、`docs/`、`.github/workflows/`。

---

## 3. 双平台开发、测试与发布

### Windows（x64，需 MSVC 终端）
```powershell
npm ci
npm test                                                    # 前端测试（scripts/*.test.mjs）
npm run build                                               # 前端构建 + 类型检查
npm run build:exe                                           # 独立测试 EXE（勿用裸 cargo build 交付）
npm run tauri -- bundle --bundles nsis --no-sign --no-binary-patching --ci  # 用测试 EXE 校验安装模板
npm run licenses                                            # 更新 THIRD_PARTY_LICENSES.md
npm run lint:workflow                                       # 校验 workflow
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
# 真实 FFmpeg 矩阵前先执行 npm run prepare:test-tools
cargo test --manifest-path src-tauri/Cargo.toml pinned_ffmpeg_test_tools_preserve_matrix_and_quantize_32_bit_to_24 -- --ignored
```
本机缺 MSVC 时可核验 PR CI 产物 `windows-native-tests` 后运行 `pwsh scripts/test-windows-lyrics.ps1 -TestExecutable <path>`。

### Linux 验收与 Arch Linux / KDE Wayland 开发

每次发布在 WSL 的仓库根目录运行 `npm run test:linux`，再核对目标提交的 GitHub PR CI 中 `Arch Linux validation`。Arch 容器负责前端、Rust、FFmpeg 和 Pacman 安装回归。Windows 检出时保留 Shell 脚本 LF 换行，便于 WSL 直接运行。下列原生开发和桌面诊断命令按需使用。

支持 Arch 系 x86_64 / KDE Wayland（应用 ID `io.github.vki.resona`，统一包名 `resona`，无 AUR）；音频走 PipeWire/ALSA，压缩用系统 `/usr/bin/ffmpeg`。

```bash
sudo pacman -S --needed base-devel rust nodejs npm webkit2gtk-4.1 libayatana-appindicator alsa-lib openssl gtk-layer-shell polkit desktop-file-utils qt6-base kio pipewire-alsa ffmpeg xdg-desktop-portal xdg-desktop-portal-kde kio-fuse kio-extras
npm ci && npm run build:linux && npm run start:linux        # 开发用 npm run dev:linux
npm run test:linux && npm run build
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo test --manifest-path src-tauri/Cargo.toml --locked
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets --locked --features tauri/custom-protocol -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --locked ffmpeg -- --ignored --test-threads=1
python3 scripts/test-linux-desktop.py                       # 可选桌面诊断，需先退出其他实例
```
可选的 KDE 原生会话回归（`native_layer_surface_lifecycle` / `native_shadow_lifecycle` / `native_window_controls_and_geometry`）在独立 `XDG_DATA_HOME`/`XDG_CACHE_HOME`（保留 `XDG_CONFIG_HOME` 与字体）与 `GDK_BACKEND=wayland` 下加 `--features tauri/custom-protocol -- --ignored --nocapture --test-threads=1` 串行运行。

### CI/CD 与质量门禁
- **CI / CD**：PR 触发 `.github/workflows/pr-validation.yml`（Windows 全量 `npm test` + Rust；Arch 容器 `npm run test:linux` + Rust + FFmpeg + Pacman 安装回归），`PR validation` 通过方可合并；`main` push 触发 `.github/workflows/main-merge-delivery.yml` 构建、验签并发布。每版本仅一个 `v<version>` tag，发布说明在 `docs/releases/<version>.md`（极简英文 Markdown）。
- **视觉覆盖**：主窗口 `1080×700` / `760×520` / `420×720` / `360×600`、压缩 `720×500`、明暗主题（浏览器仅证布局与样式，原生材质与硬件需实机验证）。

---

## 4. Agent 硬性约束

- 开始工作前阅读本文件及 `docs/plans/` 下当前版本方案与台账；本机存在 `.local-docs/llms-full.txt` 时用 `rg` 按需检索 Mantine API（不上传仓库）。
- 优先使用现有库与服务，禁止静默吞错、禁止在 Win32/COM/D-Bus 回调中做重 I/O 或等播放锁、禁止持 UI 竞争的 service mutex 同步查窗口几何、禁止自动升级依赖大版本（新增依赖须兼容 `GPL-3.0-only` 并更新 `THIRD_PARTY_LICENSES.md`）。
- 涉及播放生命周期、数据库、文件写入和转换的改动必须有自动验证；完成任务后同步更新本文件第 1 节与当前版本台账，冲突时以当前代码与测试结果为准。
