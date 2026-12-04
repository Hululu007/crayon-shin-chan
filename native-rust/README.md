# Rust 桌面实现

本文对应 **v0.1.13**：Rust / Dioxus 实现桌面界面与业务，WebView2 承载 ArtPlayer 和媒体适配脚本，独立 Java 宿主运行第三方 Spider。旧 `src/` 保留为 Electron 功能、样式与数据契约对照，Rust 发布包不含 Electron。

安装入口、配置使用和实机截图见 [根 README](../README.md)，版本历史见 [CHANGELOG](../CHANGELOG.md)。软件不提供或托管影视内容，请使用合法、可信且获授权的来源。下载与发布状态以 [Releases](https://github.com/byqianye/crayon-shin-chan/releases) 为准。

## 运行环境与数据

Windows x64 需要 Microsoft Edge WebView2 Runtime。普通安装包自带 Java 宿主、JRE、dex2jar 与 unidbg，无需用户另装 Rust、Node.js 或 Java。默认安装目录为 `%LOCALAPPDATA%\Programs\crayon-shin-chan-rust`，允许改为当前用户可写目录；程序未代码签名，SmartScreen 可能提示发布者未知。

默认数据位于 exe 同级的 `data/`；安装升级与卸载保留该目录。包内不携带用户设置、API Key、收藏或观看历史。迁移旧版时先退出两个版本并备份数据，再复制旧 `data/` 与需要的本地预设文件；不要覆盖较新记录，也不要让两版同时写同一目录。

| 参数或目录 | 作用 |
|---|---|
| `--data-dir <目录>` | 指定独立数据目录，优先于环境变量 |
| `CRAYON_DATA_DIR` | 未提供命令行参数时的数据目录 |
| 「设置 → 关于」 | 查看实际数据目录 |
| `SPIDER_HOST_ROOT` | 开发时指定 Spider 宿主目录 |
| `spider-host/`、`resources/spider-host/` | 程序同级的宿主查找位置 |

免安装 ZIP 需完整解压。GNU 构建的 `WebView2Loader.dll` 必须与 exe 同级；MSVC 使用静态加载器。

## 功能与模块

| 模块 | 职责 |
|---|---|
| storage / model | 兼容原版 JSON、设置、收藏与历史；原子写入和坏文件保护 |
| config / sources | TVBox、多仓、图片包装与加密配置、手动站点、同步与忽略记录 |
| http / health | 连接复用、超时、取消、请求头和健康记录 |
| catalogue / cms / html_rules / category | 聚合搜索、分类、详情、首页与有界缓存 |
| websites | 看看鸭、Animoe 网站适配，分集与按需媒体解析 |
| media / media_probe / live | 地址解析、浅探测、媒体代理、直播和多线路 |
| player / mpv / playback / ai | 外部播放器、IPC、进度、续播与 AI 服务 |
| spider | jar / dex 缓存、Java JSON-RPC、并发、取消与进程回收 |
| ui | Dioxus 界面、播放器桥、弹幕搜索与导入、实时超分、抽帧和窗口生命周期 |

首页按完成顺序逐栏目显示，最终仍保持配置顺序；分类目录逐站显示，已就绪站点的影片先出。缓存和共享请求复用结果，配置 revision 改变后失效；切页、换分类与配置变化会取消过期加载，旧结果不能覆盖新页面。此行为改善首批内容等待时间，不等于公网请求或整个应用按固定比例提速。

## 弹幕

点播页「弹幕」面板支持导入 UTF-8 Bilibili XML，以及搜索作品、选择剧集加载在线弹幕。本地文件和在线响应限 20 MiB、最多 50,000 条；支持滚动、顶部和底部弹幕。显示开关、透明度与字号使用播放器内的弹幕菜单。弹幕仅叠加在内置点播播放器上，切集后重新选择，直播与外部播放器不叠加。

在线功能需先在「设置 → 通用 → 弹幕服务」填写弹弹 play 兼容服务的根地址并保存；支持保留服务路径前缀，地址也可包含结尾 `/api/v2`。服务需提供 `GET /api/v2/search/anime?keyword=…`、`GET /api/v2/bangumi/:id` 和 `GET /api/v2/comment/:id?format=json`。默认地址留空，不绑定公共镜像。关闭在线开关不影响本地 XML。

渲染使用 [ArtPlayer 官方弹幕插件](https://github.com/zhw2590582/ArtPlayer/tree/master/packages/artplayer-plugin-danmuku)，服务接口参考 [danmu_api](https://github.com/huangxd-/danmu_api)。加载替换按播放器会话串行执行，等待插件完成才显示成功；初始化期间导入的数据会在就绪后加载。作品和剧集请求共用加载锁，离开页面取消请求，避免旧响应覆盖当前选择。

## 实时超分

「设置 → 通用 → 实时超分」保存下次播放的默认档位；当前播放可在 ArtPlayer 齿轮菜单临时调整。旧设置兼容，默认 `auto`，非法值归一化。

| 配置值 | 界面标签 | 处理方式 |
|---|---|---|
| `auto` | 自动（推荐） | 按实测负载逐级选择档位 |
| `off` | 关闭，保持原画 | 不绘制超分 |
| `low` | 轻量放大 | 单遍放大与有界锐化 |
| `balanced` | FSR 均衡 | FSR 1 EASU 边缘自适应放大 |
| `high` | FSR 高画质 | EASU 后增加 RCAS 自适应锐化 |

手选档位是画质上限，仍受性能保护约束。新上下文从轻量档开始，先暖机约 2 秒；持续良好余量约 6 秒才升一级。解码掉帧、呈现节奏或 GPU 耗时超预算时降档；退到原画后至少冷却 15 秒，再以轻量档探测并重新暖机。GPU 单帧预算为 `min(6, 300 / fps)` 毫秒，没有可靠、匹配的异步 GPU 计时时保持轻量档，不按显卡型号猜测性能。

帧率采用有界稳定窗口估计；周期掉帧、PTS 抖动和真实帧率改变有组合回归，避免单帧异常重置校准和掉帧保护。策略与渲染器分别位于 [super_resolution_policy.js](src/ui/super_resolution_policy.js) 和 [super_resolution.js](src/ui/super_resolution.js)，经 [player_bridge.js](src/ui/player_bridge.js) 接入。

只在实际需要放大时处理，输出上限 3840×2160，输出工作量超过 500MP/s 时旁路。原 video 保持解码、音频、字幕与时钟，canvas 只负责画面放大。这是空间超分，不能恢复已丢失的真实细节，不包含 AI 修复或补帧。

以下情况使用原视频：暂停、后台、画中画、原生 video 全屏、画面翻转或不支持的布局、原生字幕、AI 抽帧、软件渲染、WebGL2 不可用、GPU 故障，以及检测到 HDR PQ / HLG。HDR 判断受 WebView2 的 VideoFrame 色彩信息能力限制。外部播放器自行处理画质；GPU 错误不会作为媒体错误触发直播换线。

## 媒体诊断与播放联动

播放和直播页支持按需诊断。浅探测最多读取前 4KiB，限制总时长并支持取消；先看内容特征，再看响应类型和后缀。报告包含识别依据、HTTP 状态、采样量与错误类别，不返回原始地址、请求头或正文；`decodeVerified` 始终为 false，连通与识别不等于解码出画。

内置播放器使用 ArtPlayer / hls.js，mpegts.js 转封装 FLV / MPEG-TS，Shaka 加载 DASH，不做本地转码。DASH 请求经过本机代理，按最终地址处理清单重定向、BaseURL 与 SegmentTemplate，保留 Range；跨域跳转按目的域重新计算授权头。编码与 MSE 支持取决于 WebView2，不承诺 DRM 授权支持。HTTP 解析接口支持 type=1/2，type=0 浏览器嗅探未实现。

真正的 `mpv.exe` / `mpv.com` 使用 Windows 命名管道 IPC 回传进度、暂停和结束。切换前先保存最后进度，返回内置前等待 mpv 最终快照与回收；离开页面、窗口退出和启动取消均绑定会话，旧事件不覆盖新集。直播不写点播历史；其他播放器（含 mpv.net 包装器）独立启动，不承诺进度回传。

## 网站源与 Spider

在设置的内置推荐订阅中添加「看看鸭与 Animoe」，或导入 [website-sources.json](../samples/website-sources.json)。首次启动不自动添加两站；旧 Electron 版不支持专用网站适配。Rust HTTP 适配器复用 Catalogue、Media、连接池和缓存，无需浏览器或 Java Spider；播放地址按需解析，请求支持取消、总超时、缓存容量和分页上限。

站点与播放页执行同源限制，外域分集不进入通用嗅探；媒体重定向按目的域处理请求头，站点 Cookie / Authorization 不授予外域 CDN。Animoe 媒体重定向要求同源。媒体内容签名检查拒绝验证页及伪装错误页，但不能证明 WebView2 已解码。

带 Spider 文件的 `csp_*` jar / dex 支持首页、分类、搜索、详情、播放、取消与宿主重启。第三方 Spider 默认关闭；jar 属于可执行代码，独立 JVM 不是安全沙箱。Python / JavaScript、浏览器依赖、DexNative、`Pan.init` 递归及上游 TLS、签名和断连仍有兼容边界。

dex2jar 可能提前生成 22 字节空 ZIP，不能以文件非空或退出码成功判断缓存可用。加载器检查 ZIP 目录与目标 Spider 类，转换写入独占临时 JAR，校验后才改名；原 DEX 有效时可本地恢复。取消、超时、future 丢弃或 runtime 关闭时回收转换进程和临时输出；不以宿主 ping 替代真实类加载验证。

## 构建与验证

以下命令均在仓库根目录执行。需要 PowerShell 7、pnpm 11.25.0、Rust 与 Windows C/C++ 工具链；GNU 使用 MinGW-w64（含 windres），MSVC 使用 Visual Studio C++ Build Tools / Windows SDK。Java 宿主构建需要 JDK 17。

```powershell
pnpm install --frozen-lockfile
pnpm spider:deps
pnpm spider:build
pnpm spider:unidbg
pnpm spider:runtime
pnpm dev
```

Rust 构建嵌入既有媒体脚本、图标与样式。构建脚本支持 `-Profile`、`-Target`、`-Run`、`-DataDir`，遵守 `CARGO_TARGET_DIR` 并打印真实 exe 路径；GNU 从 Cargo 锁定依赖复制匹配架构的加载器并校验 SHA256。

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File native-rust/scripts/build.ps1 -Profile debug -Run -DataDir <独立目录>
pnpm build:rust
```

使用隔离数据验收，避免直接写已安装版数据。共用 `CARGO_TARGET_DIR` 时，无桌面测试可能覆盖 debug 同名程序，UI 验收前须最后重建 desktop。

```powershell
cargo fmt --manifest-path native-rust/Cargo.toml -- --check
cargo check --locked --manifest-path native-rust/Cargo.toml --all-targets
cargo clippy --locked --manifest-path native-rust/Cargo.toml --all-targets -- -D warnings
cargo test --locked --manifest-path native-rust/Cargo.toml --tests
cargo test --locked --manifest-path native-rust/Cargo.toml --no-default-features
node scripts/player-bridge-contract.mjs
node scripts/danmaku-browser-smoke.mjs
node scripts/super-resolution-policy-contract.mjs
node scripts/super-resolution-render-contract.mjs
pnpm ci:check
```

弹幕 browser smoke 使用真实 ArtPlayer、弹幕插件与播放器桥，在隔离 Chromium 窗口中以离线合成视频验证模式、跳转、替换、清空和会话回收；它不能替代 Rust / WebView2 验收。

真实 GPU 与 WebView2 验收：

```powershell
node scripts/super-resolution-gpu-smoke.mjs
node scripts/super-resolution-webview-smoke.mjs <新构建的crayon-rust.exe>
node scripts/super-resolution-webview-smoke.mjs <新构建的crayon-rust.exe> --fullscreen-only
node scripts/danmaku-webview-smoke.mjs <新构建的crayon-rust.exe>
```

GPU smoke 使用隔离 Electron 窗口和合成视频验证 shader、像素、布局与资源回收，其中均衡和高档使用固定档位夹具，不能据此认定自动策略已升档。WebView2 smoke 运行真实 Rust exe 内嵌代码、独立数据目录和随机调试端口，验证全屏、解码、自动策略、菜单、故障回退和销毁，结果 JSON 写入 TEMP；`--fullscreen-only` 只执行全屏回归。两者都不代表完整硬件或公网片源矩阵。

弹幕 WebView2 smoke 使用本机 HTTP 服务与合成视频，通过真实界面验证在线搜索、作品和剧集选择、Rust 规范化、零秒及三种显示模式、清空和切集会话隔离；不会修改已安装版数据。它不覆盖 Rust 原生文件选择器或公网弹幕服务可用性，本地 XML 的解析与渲染分别由 Rust 契约和 Electron 文件导入自测覆盖。

## 弹幕开发验收（2026-12-04）

v0.1.13 本机默认功能测试 142 项、关闭默认功能测试 139 项通过；每套另有 4 项需要真实 mpv 或公网条件的测试显式忽略。fmt、all-targets check、严格 Clippy、69 项 JavaScript 契约、47 项 CI 约束通过。Electron 对照版真实 XML 文件导入与三种模式的生产自测 196 项通过。

真实 Rust / Dioxus / WebView2 使用本机 HTTP 桩和离线合成视频，通过界面完成搜索作品、选择剧集、加载零秒及滚动/顶部/底部弹幕、清空重载、切到下一集和旧会话拒绝。页面异常为 0，进程、调试端口、HTTP 服务和独立数据目录均已回收。这些记录不代表公网弹幕服务、原生 XML 对话框、正式发布或安装升级已验收。

本机优化 release 构建再次通过弹幕、超分和全屏完整回归，包括五档菜单、暂停恢复、真实 GPU 上下文丢失回退、会话替换和六项全屏检查。40 秒自动策略观察保持轻量档，不能据此声称自动升至高画质。ZIP 内 1,389 个文件哈希、完整 Spider 运行时和许可校验通过；生产依赖审计无已知漏洞。

## 历史开发验收（2026-11-29）

| 本机检查 | 结果 |
|---|---|
| Rust desktop 测试 | 130 项通过，另 4 项需真实 mpv 或公网条件的测试显式忽略 |
| 关闭默认功能 | 完整回归通过 |
| JavaScript 契约 | 共 60 项：bridge 19、policy 22、renderer 19 |
| CI 约束 | 本机 45 项通过 |
| Rust 静态与构建 | fmt、all-targets check、严格 Clippy、debug / release desktop 构建通过 |

这些是开发验证记录，不代表本次 GitHub Actions、正式安装或 Release 已完成；发布状态需查看对应提交与发布页面。

真实 Rust / Dioxus / WebView2 验收使用 exe 自带策略和渲染器，没有替换策略或伪造 GPU / 掉帧数据。样本是本机 MediaRecorder 录制的 48 秒连续 VP8 / WebM 合成图案，输入 1280×720、输出 1920×1080，自动策略观察约 40 秒；GPU 为 RTX 5070 Laptop / ANGLE D3D11。

| 相对时间 | 观察到的自动策略行为 |
|---|---|
| 1.687 秒 | 启动压力触发 over-budget，退到原画 |
| 16.703 秒 | 冷却后探测，恢复轻量档 |
| 24.722 秒 | 有持续余量，升到均衡档 |
| 30.826 秒 | 再升到高画质 |
| 41.294 秒 | 仍为高画质，末段约 10 秒保持高档 |

实际绘制 low 266 次、EASU 498 次、RCAS 315 次；191 个有效异步 GPU 查询的中位数为 **0.750ms**，**P95（最近秩法）为 2.588ms**。查询混合不同档位，不能解释为某个固定档位的性能基准。观察结束时 `totalVideoFrames=1219`、`droppedVideoFrames=1`。

五档菜单、暂停 / 关闭 / 恢复、同 session 替换、旧事件隔离和重复销毁通过。真实 `WEBGL_lose_context` 后 canvas 隐藏、原因记录为 `gpu-context-lost`，原视频继续且未新增 bridge 媒体错误；页面异常为 0。GPU 资源、帧回调、测试进程、调试端口与独立 profile 均已回收。

以上超分样本记录来自 v0.1.11，仅证明该机合成视频的解码、自动策略与回退流程，不能推及全部影视片源、硬件、长时间播放或主观画质。系统原生 PiP、低性能硬件、完整编码与公网矩阵仍需另行验收。历史 Electron 对照测试不能替代 Rust 窗口验收。

v0.1.12 的全屏使用独立根级 `fullscreenchange → Dioxus → set_fullscreen` 通道，与媒体 session 事件分离。Windows 由 Tao 保存和恢复窗口位置、尺寸及最大化状态；销毁只退出当前播放器所属的 DOM 全屏。关闭窗口时在异步保存之前捕获进入全屏前的尺寸。

2026-11-29 本机真实 WebView2 回归：全屏内容从 1440×900 扩至当前屏幕 1707×1067（CSS 像素）；全屏按钮、Esc、双击播放处理、网页全屏边界和销毁退出均通过。另以 Sintel 本机视频和 Windows UI 验证标题栏、边框、任务栏消失，最大化→全屏→Esc 保持最大化，Alt+F4 全屏关窗保存原来的 1706.67×996 窗口尺寸并退出进程。全屏截图见根 README；未验证多显示器切换和所有 DPI 组合。

最终 v0.1.12 release 构建重跑全屏及超分完整 WebView2 回归通过。40 秒自动策略观察记录到轻量、关闭和均衡档，最终稳定在均衡档，未观察到自动升至高画质；GPU 查询完成 190 次，页面异常为 0，测试进程、随机调试端口和独立数据目录均已回收。

## Windows 发布包

制作安装器需要 NSIS，可通过 PATH、`MAKENSIS_PATH` 或现有 electron-builder 缓存定位。打包前应备齐 `spider-host/` 的 out、lib、runtime、dex-tools、unidbg-libs 与 unidbg-out。

```powershell
pnpm package:rust
node scripts/release-check.mjs --rust --version 0.1.13 --write-checksums
node scripts/release-notes.mjs --rust --version 0.1.13 --write
```

`release/rust/` 的发布资产为：

- `CrayonShinChan-0.1.13-rust-x64.exe`
- `CrayonShinChan-0.1.13-rust-x64.zip`
- `SHA256SUMS-rust.txt`

包内包含 exe、GNU 加载器、图标、完整 Spider 运行时、第三方许可、`version.json` 与逐文件 `FILES.sha256`，排除用户 `data/` 和 Electron。发布说明由脚本生成；验证脚本检查版本、文件清单、运行时和许可。

`v*` 标签工作流只创建草稿，不覆盖已有正式 Release。请以目标提交的检查结果、实际安装验收和 Releases 页面为准，不将本地开发通过等同于已发布。

## 历史验收与边界

以下保留有用的历史证据，测试数量、安装清单及源站状态只对应当时版本。

### 网站样本（2026-11-28）

看看鸭首页返回 24 部、4 类；搜索“庆余年”2 部，详情 8 条线路、273 个分集条目。搜索约 0.23–0.55 秒、详情约 0.28–0.33 秒、缓存命中约 2 毫秒。最近更新作品的一条 HLS 通过内容签名检查，未验证播放器出画；“庆余年”前四条线路返回 403 / 404，曾发现上游签名已过期约 16 分钟。Animoe 被 Cloudflare 拦截，非标准 `enc` 清单明确不支持，未完成真实播放验收。

### 媒体与缓存恢复（2026-11-27）

Rust / WebView2 对本机 H.264 / AAC 的 MP4、HLS、FLV、MPEG-TS、DASH 样本观察到实际解码出帧；无后缀 FLV 与经 302 重定向的无后缀 DASH 各解码 300 帧。真实 mpv 11 项 IPC 契约通过，使用 null 音视频输出，验证时间、进度、续播与进程回收，不证明可见窗口或扬声器输出。

坏缓存验收从 22 字节空 ZIP 自动恢复出包含 AppRJ.class 的 957 条目 JAR。AppRJ 搜索“庆余年”返回 2 部、3 条线路、138 集；线路四播放至 34.89 秒、1280×720、875 帧，线路三仍为 HTTP 404。同日已安装版本的缓存恢复、搜索与详情再次确认，安装后复验未播放影片；该记录不代表当前版本安装或所有线路通过。

### Rust 迁移（2026-11-25）

当时的 48 项 Rust 契约、fmt、check、严格 Clippy 与 release 构建通过；TypeScript 服务 26 项和 Electron 窗口 185 项断言属于原版对照证据。

隔离 Rust 窗口使用本机 HTTP 桩完成导入、同步、搜索、详情、收藏历史、分类三页、测试审计、MP4 播放、切集切线、直播失败换线、AI 资料 / 三帧画面总结、设置保存、重启与退出保存。NSIS 在含中文与空格的隔离目录验证安装、重复安装保留数据与卸载保留数据；正式 v0.1.7 安装的 427 个文件哈希及旧数据迁移核对通过。均属于当时版本证据，不是本版发布验收。

全公网源矩阵、逐页像素对照、所有外部播放器与 AI 取消按钮桌面交互尚未全面验收。共享逻辑有契约覆盖不能替代完整 UI 交互验证。

### 迁移阶段固定样本性能（2026-11-25）

`scripts/benchmark.mjs` 将原版真实 TypeScript 服务生成临时 Node 对照程序，与 Rust release 核心服务请求相同本机 HTTP 桩。样本为 32 站、并发 8、每请求延迟 25ms、每站返回 100 条取 30 条；运行 10 轮，剔除首轮后取 9 轮中位数，比较 960 条搜索与 1200 条去重结果，并做 5 组去重逐字段对照。

| 指标 | 原版 Node | Rust release 核心服务 |
|---|---:|---:|
| 搜索首条结果 | 41.32ms | 37.36ms |
| 搜索总耗时 | 155.11ms | 151.53ms |
| 去重：未知年份 | 6.79ms | 5.42ms |
| 去重：已知年份 | 4.56ms | 4.85ms |

固定样本中已知年份去重略慢，没有整体启动、内存或真实源性能结论，也不承诺所有远程 Spider 持续可用。

## 着色器来源与许可

EASU 与 RCAS 取自 [SharpView 着色器](https://github.com/skateddu/sharpview-fsr-video-upscaler/tree/e5e7b56755d123c076ce1c6eb0605721f0027c48/src/core/shaders)，固定提交 `e5e7b56755d123c076ce1c6eb0605721f0027c48`，移植自 [AMD FidelityFX FSR 1](https://github.com/GPUOpen-Effects/FidelityFX-FSR)。本地文件为 [easu.frag.glsl](src/ui/shaders/easu.frag.glsl) 和 [rcas.frag.glsl](src/ui/shaders/rcas.frag.glsl)。

保留 [SharpView MIT 声明](../licenses/SharpView.txt)（Copyright 2026 Andrea Cadeddu）及 [AMD MIT 声明](../licenses/FidelityFX-FSR.txt)（Copyright 2021 Advanced Micro Devices）。打包脚本收录并校验两份声明；其余组件见包内 THIRD-PARTY-NOTICES、licenses 和 JRE 的 legal 目录。项目本身使用 [MIT](../LICENSE)。
