# 蜡笔小新

<img src="build/icon.png" alt="蜡笔小新应用图标" width="128" height="128" />

Windows 影视聚合客户端，支持 TVBox 配置订阅。当前桌面界面与业务使用 **Rust / Dioxus / WebView2**，内置播放器使用 ArtPlayer，第三方 Java Spider 由随包 JVM 运行。

项目源自 [hgtuj5688/tvbox-desktop](https://github.com/hgtuj5688/tvbox-desktop)（MIT）。名称仅作项目代号，与《蜡笔小新》版权方无关。软件不提供、不托管影视内容，请使用合法、可信且获授权的配置源。

| 项目 | 当前说明 |
|---|---|
| 版本 | **v0.1.13 · Rust 桌面版**，下载与发布状态以 [Releases](https://github.com/byqianye/crayon-shin-chan/releases) 为准 |
| 平台 | Windows x64，需要 Microsoft Edge WebView2 Runtime |
| 播放 | HLS、FLV / TS、DASH、普通 MP4；内置播放与外部播放器 |
| 实时超分 | 自动、关闭、轻量、FSR 均衡、FSR 高画质；根据实际负载升降档 |
| Spider | 随包提供 Java 宿主、JRE、dex2jar 与 unidbg 桥 |
| 数据 | 默认保存在程序同级的 `data/`，兼容原版 JSON 数据格式 |
| 发布包 | Rust 安装包、免安装 ZIP、SHA256 校验清单 |

## 界面预览

![v0.1.11 Rust 实机：首页](shots/rust-home.png)

![v0.1.11 Rust 实机：设置与实时超分](shots/rust-settings.png)

![v0.1.11 Rust 实机：播放器与实时超分菜单](shots/rust-player-sr.png)

以上三张为 v0.1.11 Rust 界面截图，使用独立演示数据与本地 CMS 展示应用布局和操作入口；首页封面为自制示意。下图为全屏修复后的 Rust / WebView2 实机画面，播放器覆盖整个显示器，保持原视频宽高比：

![Windows 真全屏实机：隐藏标题栏、边框和任务栏](shots/rust-player-fullscreen.png)

播放器素材为 Sintel 预告片，© Blender Foundation / durian.blender.org，按 [CC BY 3.0](https://durian.blender.org/sharing/) 署名使用。截图不代表所有配置源或线路可播放。开发验收与历史记录见 [Rust 文档](native-rust/README.md)，版本变化见 [CHANGELOG](CHANGELOG.md)，配置规范见 [功能框架](功能框架.txt)。

## 下载安装与升级

从 [Releases](https://github.com/byqianye/crayon-shin-chan/releases) 下载同一版本的文件；v0.1.13 的文件命名如下：

| 文件 | 用途 |
|---|---|
| `CrayonShinChan-0.1.13-rust-x64.exe` | NSIS 安装版，提供桌面、开始菜单快捷方式与卸载入口 |
| `CrayonShinChan-0.1.13-rust-x64.zip` | 免安装版，完整解压后运行 `crayon-rust.exe` |
| `SHA256SUMS-rust.txt` | 安装包与 ZIP 的 SHA256 校验值 |

默认安装目录为 `%LOCALAPPDATA%\Programs\crayon-shin-chan-rust`，可在向导中改为当前用户可写目录。普通使用不需要安装 Rust、Node.js 或 Java；系统缺少 WebView2 Runtime 时，从 [Microsoft 官网](https://developer.microsoft.com/microsoft-edge/webview2/) 安装。程序尚未代码签名，Windows SmartScreen 可能显示发布者未知。

免安装包需保留 `spider-host/`、`licenses/` 等目录。GNU 构建的 `WebView2Loader.dll` 必须与 exe 同级；包内 `version.json` 标识版本，`FILES.sha256` 可核对解包后的文件。安装升级和卸载均保留 `data/`，升级前仍建议退出程序并备份数据。

从旧 Electron 版迁移：

1. 退出两个版本，备份旧程序目录中的 `data/`。
2. 将 Rust 版安装或解压到新目录，再复制旧 `data/`，包括需要的预设本地文件。已有 Rust 数据时先备份，避免覆盖新记录。
3. 启动 `crayon-rust.exe`，核对订阅、设置、收藏和观看历史；快捷方式应指向 Rust 程序。两个版本不要同时写同一数据目录。

开发与隔离验收可用 `--data-dir <目录>` 或 `CRAYON_DATA_DIR` 指定数据目录，命令行优先；当前路径可在「设置 → 关于」查看。包中不携带用户设置、API Key、收藏或观看记录。

## 首次配置与使用

1. 首次启动会添加内置公开采集订阅和肥猫订阅并尝试同步。失败时保留缓存；手动删除或停用后不自动恢复。可在配置源管理页导入自己的 TVBox URL、本地 JSON 或多仓配置。
2. 在「影视源」页启停、筛选或测试站点。第三方 Spider 默认关闭，仅为可信来源启用；测试连通性不等于影片实际可播。
3. 从首页、分类或搜索进入详情，选择线路和分集。继续观看会恢复同一站点、影片、线路与集数的进度；离开页面、暂停或关闭窗口时保存最终进度。
4. 直播支持 M3U / TXT、多线路合并与失败换线。外部播放器可自动检测，未找到的自定义路径可在设置中填写；真正的 `mpv.exe` / `mpv.com` 支持进度和续播联动。
5. AI 资料与画面总结仅在点击后向设置中的服务发送请求。画面总结发送抽取帧，不发送音轨或播放 URL；模型需支持图像输入，API Key 保存在本机设置中。

首页和分类会先显示已完成的快源内容，再补齐其余结果。搜索支持有界并发、取消、同名影片合并与解说过滤；收藏、观看历史及首页继续观看使用本地数据。

播放器最右侧「全屏」按钮会进入 Windows 真全屏；按 Esc 或再次点击退出，恢复原窗口大小与最大化状态。旁边的「网页全屏」仅铺满应用内容区。全屏仍保持片源宽高比，宽银幕影片在较高的屏幕上可能保留上下黑边。

## 实时超分与智能升降档

在「设置 → 通用 → 实时超分」选择默认档位并点击「保存设置」，默认值在下次播放生效。当前播放可在播放器齿轮菜单「实时超分」临时调整，默认使用自动档。

| 档位 | 处理方式 |
|---|---|
| 自动（推荐） | 从轻量档开始，根据真实性能余量逐级升档，负载高时降档或回原画 |
| 关闭，保持原画 | 关闭超分绘制 |
| 轻量放大 | 单遍放大与有界锐化 |
| FSR 均衡 | FSR 1 EASU 边缘自适应放大 |
| FSR 高画质 | EASU 放大后增加 RCAS 自适应锐化 |

手动选择是画质上限，仍受性能保护约束；选择高画质不会强制跳到最高档。策略根据帧率、解码掉帧、呈现节奏与异步 GPU 耗时判断，不按显卡型号推测性能。持续有余量才升一级，过载后会冷却再尝试；没有可靠 GPU 计时时保持轻量档。

这是空间放大，不是 AI 修复或补帧，不能恢复源视频已丢失的真实细节。只在需要放大时处理，输出最多 3840×2160；原 video 保留解码、音频、字幕和时钟。暂停、后台、画中画、原生视频全屏、翻转或不支持的布局、原生字幕、AI 抽帧、软件渲染、WebGL2 不可用及 GPU 故障时回到原视频。检测到 HDR PQ / HLG 时也旁路，检测能力受 WebView2 色彩信息接口限制。外部播放器使用自身的画质处理。

**本机开发实测（2026-11-29）**：Rust / Dioxus / WebView2 使用连续合成图案 WebM，1280×720 放大到 1920×1080。RTX 5070 Laptop / ANGLE D3D11 上，自动策略从启动压力保护逐步恢复至轻量、均衡、高画质；191 个有效异步 GPU 查询的中位数为 0.750ms、P95（最近秩法）为 2.588ms，观察结束累计 1219 帧、掉帧 1。五档菜单、暂停恢复和真实 GPU 上下文丢失回退通过。此结果不代表全部硬件、影视片源、长时间播放或主观画质，详见 [验收方法与边界](native-rust/README.md#开发验收2026-11-29)。

## 看看鸭与 Animoe 网站源

在「设置 → 内置推荐订阅」添加「看看鸭与 Animoe」，或导入 [website-sources.json](samples/website-sources.json)。首次启动不会自动添加这两站；旧 Electron 版不支持专用网站适配。

Rust HTTP 适配器复用分类、搜索、详情、缓存和播放器，按需解析媒体地址，无需启动浏览器或 Java Spider。请求支持取消、总时限和有界分页；站点页面执行同源限制，媒体重定向按目的域处理请求头，站点凭据不会转发给外域媒体主机。媒体内容签名检查会拒绝伪装成视频的错误页，但签名通过不等于解码出画。

**历史公网样本（2026-11-28）**：看看鸭首页返回 24 部、4 类；“庆余年”搜索 2 部，详情 8 条线路、273 个分集，搜索约 0.23–0.55 秒、详情约 0.28–0.33 秒、缓存命中约 2 毫秒。另一部最近更新作品的一条 HLS 通过媒体内容签名检查，未验证播放器出画；“庆余年”前四条线路返回 403 / 404，曾观察到过期约 16 分钟的上游签名。Animoe 当时被 Cloudflare 拦截，未完成真实播放验收；非标准 `enc` 清单明确报不支持。站点页面、验证策略与签名地址可能变化，不承诺当前全部源可用。

## 播放与 Spider 支持边界

- 内置播放器使用 hls.js、mpegts.js 和 Shaka 处理 HLS、FLV / TS 与 DASH，不做本地转码。浅探测最多采样前 4KiB，识别与连通性不等于解码能力；编码和 MSE 支持取决于 WebView2，不承诺 DRM 授权支持。
- 点播播放页支持导入本地 Bilibili XML 弹幕，也支持在「设置 → 通用 → 弹幕服务」填写弹弹 play 兼容服务后在线搜索作品、选择剧集并加载弹幕。请求由 Rust 网络层发出，切集会销毁旧播放器会话并清空上一集弹幕；未配置服务地址时在线功能会明确提示。
- 真正的 mpv 通过 IPC 回传进度、暂停和结束；其他播放器（包括 mpv.net 包装器）独立启动，不承诺进度回传。自定义安装位置可能需要手填。
- 带 Spider 文件的 `csp_*` jar / dex 由独立 JVM 处理首页、分类、搜索、详情、播放、取消和重启。第三方 jar 是可执行代码，独立 JVM 不是安全沙箱。
- Python / JavaScript Spider、依赖浏览器的实现、DexNative 加固和 `Pan.init` 递归仍有兼容边界；上游 TLS、超时、空字段、过期签名和媒体断连也可能使站点失败。
- 解析接口支持 HTTP 解析（type=1/2），type=0 浏览器嗅探未实现。宿主可运行、规则可解析或探测成功均不代表所有线路可播。
- 历史桌面验收覆盖本机 HTTP 桩的导入、搜索、详情、分类、播放切集切线、直播换线、AI 总结、收藏历史、重启和退出保存；全公网源矩阵、所有编码、全部外部播放器和 AI 取消按钮的桌面交互尚未全面验收。

## 开发与构建

需要 PowerShell 7、pnpm 11.25.0、Rust 与 Windows C/C++ 工具链。MSVC 需 Visual Studio C++ Build Tools / Windows SDK；GNU 需 MinGW-w64（含 windres）。构建 Spider 需 JDK 17，制作安装器需 NSIS，可通过 `MAKENSIS_PATH` 指定。

在仓库根目录首次准备：

```powershell
pnpm install --frozen-lockfile
pnpm spider:deps
pnpm spider:build
pnpm spider:unidbg
pnpm spider:runtime
```

| 命令 | 用途 |
|---|---|
| `pnpm dev` | 编译并启动 Rust 桌面版 |
| `pnpm build:rust` | 构建 Rust release，GNU 版同时复制 WebView2 加载器 |
| `pnpm package:rust` | 生成 Rust 完整版安装包、ZIP、许可和 SHA256 清单 |
| `pnpm build:win` | Rust 打包兼容别名 |
| `cargo test --locked --manifest-path native-rust/Cargo.toml --tests` | Rust 契约回归，包含真实 Java 宿主 |
| `cargo test --locked --manifest-path native-rust/Cargo.toml --no-default-features` | 关闭桌面功能的核心服务回归 |
| `node scripts/player-bridge-contract.mjs` | 播放桥与媒体适配契约 |
| `node scripts/super-resolution-policy-contract.mjs` | 超分性能策略契约 |
| `node scripts/super-resolution-render-contract.mjs` | 超分渲染器契约 |
| `pnpm ci:check` | 本机 CI 约束检查 |
| `pnpm icon:check` | 图标同步检查 |

2026-11-29 开发验证中，130 项 Rust 测试通过，另 4 项需真实 mpv 或公网条件的测试显式忽略；关闭默认功能的完整回归、60 项 JavaScript 契约、45 项本机 CI 约束检查、fmt、all-targets check、严格 Clippy 和 debug / release 桌面构建通过。构建、GPU / WebView2 验收及打包命令详见 [Rust 文档](native-rust/README.md#构建与验证)。这些本机记录不等于本次 GitHub Actions、正式发布或安装验收已完成。

旧 `src/` 保留作功能、样式与数据契约对照；`pnpm dev:electron`、`pnpm typecheck`、`pnpm build`、`pnpm build:win:electron` 和 `pnpm build:win:lite` 属于 Electron 对照流程，不是 v0.1.13 发布目标。构建输出和依赖缓存不提交到 Git。

## CI、发布与许可

CI 包含 Rust fmt、check、严格 Clippy、两种功能配置测试与构建，并保留原 TypeScript / Electron 对照检查。发布流程核验版本、图标、契约、运行时、许可和文件清单，仅上传 Rust 包及 SHA256 清单。

`v*` 标签工作流只创建草稿，并拒绝覆盖已有正式 Release；发布状态以实际 Release 页面和对应提交的 Actions 记录为准。安装包和 ZIP 位于 `release/rust/`，不提交进 Git。

项目使用 [MIT](LICENSE)。FSR 1 EASU / RCAS 着色器取自 [SharpView 固定提交](https://github.com/skateddu/sharpview-fsr-video-upscaler/tree/e5e7b56755d123c076ce1c6eb0605721f0027c48/src/core/shaders)，源自 [AMD FidelityFX FSR 1](https://github.com/GPUOpen-Effects/FidelityFX-FSR)；保留 [SharpView MIT 声明](licenses/SharpView.txt)与 [AMD MIT 声明](licenses/FidelityFX-FSR.txt)。发布包收录第三方声明与许可，Java 许可在 `spider-host/runtime/legal/`；用户自行添加的配置与 Spider 不属于本项目发布资产。
