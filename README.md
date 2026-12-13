# 蜡笔小新

<img src="native-rust/assets/icons/icon.png" alt="蜡笔小新应用图标" width="128" height="128" />

Windows 影视聚合客户端，支持 TVBox 配置订阅。当前实现采用 **Rust 原生核心 → Rust / Dioxus 业务界面 → 播放器 bridge / WebGL 执行层**：网络、订阅、存储、源协议、弹幕调度和超分策略由 Rust 负责，JavaScript 仅用于内置播放器及其渲染执行。运行时不启动 Java、Node、Python、外部播放器或通用远程解析器。

**当前正式版本为 v0.1.16（2026-12-13 发布）。** [GitHub v0.1.16 Release](https://github.com/byqianye/crayon-shin-chan/releases/tag/v0.1.16) 提供 Windows x64 Rust 便携 ZIP；该 ZIP 的 SHA256 为 `63ab9f7e5509ec135d480e34dbafe912e8831650c6b114cc508c0fd3e0680e10`。全量 Rust 重构仍在进行；适配器注册、契约测试通过或解析出媒体地址，都不等于全部源、全部协议分支和真实播放通过。当前代码、可重复验证方式与剩余边界见下文及 [Rust 实现文档](native-rust/README.md)。

项目源自 [hgtuj5688/tvbox-desktop](https://github.com/hgtuj5688/tvbox-desktop)（MIT）。名称仅作项目代号，与《蜡笔小新》版权方无关。软件不提供、不托管影视内容，请使用合法、可信且获授权的来源。

| 项目 | 当前状态 |
|---|---|
| 平台 | Windows x64，需要 Microsoft Edge WebView2 Runtime |
| 核心与界面 | Rust / Tokio / reqwest；Dioxus 0.7.10 业务页面 |
| 播放执行 | 内置 ArtPlayer、hls.js、mpegts.js、Shaka；具体编码能力取决于 WebView2 |
| 点播与直播 | 首页、分类、聚合搜索、详情、选线选集、直播全局搜索与分页、收藏历史与续播 |
| 弹幕与超分 | Rust 弹幕时间轴；自动、关闭、轻量、FSR 均衡、FSR 高画质五档超分 |
| 影视源 | 健康度与缓存状态展示；未迁移的 Spider 分支明确报错并保留原配置行 |
| 数据 | 默认 exe 同级 `data/`，兼容原版 JSON；可指定独立目录 |
| 交付 | Cargo 开发入口与 Rust 便携目录 / ZIP 工具；原生安装器、卸载、签名及自动更新尚未完成 |

## 界面预览

以下为 **v0.1.11 历史 Rust 界面截图**，用于展示布局，不代表当前工作区所有操作均已完成验收。首页使用独立演示数据和本地 CMS，封面为自制示意。

![v0.1.11 Rust 实机：首页](shots/rust-home.png)

![v0.1.11 Rust 实机：设置与实时超分](shots/rust-settings.png)

![v0.1.11 Rust 实机：播放器与实时超分菜单](shots/rust-player-sr.png)

下图为历史全屏修复后的 Rust / WebView2 实机画面：

![历史 Rust 实机：Windows 全屏](shots/rust-player-fullscreen.png)

播放器素材为 Sintel 预告片，© Blender Foundation / durian.blender.org，按 [CC BY 3.0](https://durian.blender.org/sharing/) 署名使用。截图不代表全部配置源或线路可播放。

## 获取、运行与迁移

从 [v0.1.16 正式发布页](https://github.com/byqianye/crayon-shin-chan/releases/tag/v0.1.16) 下载 Windows x64 Rust 便携 ZIP，并用随包 `SHA256SUMS-rust.txt` 核验。当前 ZIP 的 SHA256 为 `63ab9f7e5509ec135d480e34dbafe912e8831650c6b114cc508c0fd3e0680e10`。运行需要系统已安装 WebView2 Runtime；该 ZIP 不是安装器，Rust 原生安装、卸载、代码签名和自动更新流程尚未完成。v0.1.13 是包含旧 Spider 运行时的历史包。

当前代码可在 Windows 原生构建环境中通过 [开发命令](#开发与验证) 运行。已有与目标提交对应、校验通过的 Rust portable 目录时，可手工部署：

1. 退出应用，将 portable 完整解压或复制到当前用户可写的新目录，例如 `%LOCALAPPDATA%\Programs\crayon-shin-chan-native`。保留图标、许可、版本与哈希清单；GNU 目标还需同级 `WebView2Loader.dll`，MSVC 目标使用静态加载器。
2. 系统缺少 WebView2 Runtime 时，从 [Microsoft 官网](https://developer.microsoft.com/microsoft-edge/webview2/) 安装。普通运行不需要 Rust、Node.js、Java 或 Python。
3. 从旧安装迁移时，保留旧程序目录与卸载登记、备份原快捷方式，将旧 `data/` 完整复制到新目录；目标已有较新数据时不要覆盖。桌面保留一个「蜡笔小新」快捷方式，指向新目录的 `crayon-rust.exe`。不要复制旧 JRE、`spider-host/` 或 Electron 文件作为新程序依赖。
4. 启动后核对订阅、设置、收藏和观看历史。新旧版本分别使用各自的 `data/`，不要同时写同一目录；目标已有数据时先备份并处理冲突，不要覆盖较新记录。
5. 回退时退出新程序，从保留的旧目录启动旧程序，或恢复已备份的旧快捷方式；迁移后的新记录不会自动合并回旧数据。程序尚未代码签名，Windows 可能显示发布者未知。

这是手工并行部署 / 数据迁移流程。Rust 原生安装向导、安装注册、卸载、签名与自动更新仍未完成；旧安装器的行为不能证明当前代码已具备这些能力。包内不携带用户账号、API Key、订阅、收藏或观看记录。

2026-12-06 已将 v0.1.14 MSVC Release 部署到 `%LOCALAPPDATA%\Programs\crayon-shin-chan-native`。893 个分发文件与已校验发布包逐项长度 / SHA256 一致，现有 `data/` 的 1,597 个文件与安装前最新备份一致；CLI、产品与文件版本均为 0.1.14。实际启动后首页显示 v0.1.14、2 个配置源、46 个站点及历史记录，正常关窗后应用与所属 WebView2 进程均退出。桌面仅保留一个指向本次安装的「蜡笔小新」快捷方式，回滚备份与原快捷方式副本保留。此记录不代表完整升级矩阵或所有源播放通过。

此前重构阶段的 v0.1.13 独立部署、1,481 个旧数据文件复制与启动记录保留在 [Rust 实现文档](native-rust/README.md#重构阶段安装与分发工具验证v0113)，不替代本次版本的验收。

默认数据目录为 exe 同级 `data/`。「设置 → 关于」可查看实际路径；`--data-dir <目录>` 优先于 `CRAYON_DATA_DIR`。旧版数据需手工复制，包括需要的本地预设文件。含账号和 AI 配置的数据目录应按私密文件保管。

## 首次配置与使用

v0.1.16 改进了分类结果的渐进展示、直播频道全局搜索和分页、影视源健康度与缓存信息展示，并降低了长标题模糊去重的临时内存开销。旧 Electron / JVM 对照代码中的 Store、AI 请求与 Spider 宿主生命周期修复属于源码维护，不是 Rust portable 的运行时依赖。

1. 空数据目录首次启动会添加内置公开采集订阅和肥猫订阅并尝试同步；已有订阅、已删除记录及同步缓存有各自的保留规则。可在配置源管理页导入自己的 TVBox URL、本地 JSON 或多仓配置。内置订阅是快照，不承诺上游可用。
2. 在「影视源」页检查启停状态、筛选、健康度、缓存信息并测试站点，再进行搜索、详情与播放。适配器识别、连通性或浅探测通过不等于影片可播；失败行会保留，便于定位具体阶段。
3. 从首页、分类或搜索进入详情，选择线路和分集。搜索支持有界并发、取消、同名合并与解说过滤；分类目录随站点完成逐步展示。收藏、观看历史及继续观看保存在本地。
4. 继续观看按站点、影片、线路和集数恢复进度；暂停、结束、离开页面和关窗触发会话保存。直播支持 M3U / TXT、分组、多线路、频道全局搜索和分页加载，不写入点播历史。
5. 需要账号的源可在设置的账号授权页保存本人凭据；「已设置」仅表示本地有记录。临时推送授权默认仅本机，可显式绑定可信局域网 IPv4；授权链接可写入账号，勿转发。网盘文件目录提供显式下载、取消和重试，不会因浏览目录自动下载。
6. AI 资料与画面总结需配置服务并由用户点击。画面总结发送抽取帧，不发送音轨或播放 URL；模型需支持图像输入。抽帧结束恢复原播放位置与暂停状态；页面销毁或应用关停时取消未完成请求。不能据本机桩测试推定所有 AI 服务兼容。

「设置 → 内置推荐订阅」可另加「看看鸭与 Animoe」，或导入 [website-sources.json](samples/website-sources.json)；首次启动不会自动添加这两站。Animoe 等网站可能受验证页、签名过期和上游改版影响。

播放器「全屏」进入 Windows 全屏，Esc 或再次点击退出并恢复原窗口状态；「网页全屏」只铺满应用内容区。画面保持片源宽高比，黑边不一定是故障。多显示器与全部 DPI 组合仍需验证。

## 弹幕与实时超分

点播页「弹幕」面板支持导入 UTF-8 Bilibili XML、在线搜索作品并选集加载，以及读取已实现源协议返回的自动弹幕元数据。自动匹配可能无结果或失败，可清空后手动选择；不将平台枚举或本地合同当作全网弹幕可用性。Rust 负责解析、排序、时间轴、轨道与碰撞控制，支持滚动、顶部和底部三种模式。显示开关、透明度和字号位于 Rust / Dioxus 弹幕面板；切集销毁旧会话，旧响应不能覆盖新集。

在线搜索需在「设置 → 通用 → 弹幕服务」填写弹弹 play 兼容服务根地址并保存，默认留空。该处的在线开关同时控制手动在线搜索与源自动弹幕加载，不影响本地 XML，也不代替播放页的显示开关；源自动弹幕使用源元数据和已实现的平台协议，不以此服务地址代替。手动搜索服务需要 `/api/v2/search/anime`、`/api/v2/bangumi/:id`、`/api/v2/comment/:id` 接口。弹幕仅叠加于内置点播播放器，详见 [弹幕边界](native-rust/README.md#弹幕)。

「设置 → 通用 → 实时超分」保存下次播放的默认值；当前播放使用视频下方的 Rust / Dioxus 控件，收到播放器应用回执后才持久化。音轨和字幕也由 Rust 控件选择，并校验会话与轨道 revision。

| 档位 | 处理方式 |
|---|---|
| 自动（推荐） | 从轻量档开始，按实际性能余量逐级升降档 |
| 关闭，保持原画 | 不进行超分绘制 |
| 轻量放大 | 单遍放大与有界锐化 |
| FSR 均衡 | FSR 1 EASU 边缘自适应放大 |
| FSR 高画质 | EASU 放大后增加 RCAS 自适应锐化 |

手选档位是画质上限，仍受性能保护约束；不按显卡型号推定性能。策略使用帧率、解码掉帧、呈现节奏及异步 GPU 耗时，持续有余量才升档，过载后降档并冷却；缺少可靠 GPU 计时时保持轻量档。

这是空间放大，不是 AI 修复或补帧，不能恢复已丢失的真实细节。只在需要放大时处理，输出最多 3840×2160。暂停、后台、PiP、原生视频全屏、原生字幕、AI 抽帧、HDR 检测命中、软件渲染或 WebGL/GPU 故障等条件下旁路至原视频；HDR 检测受 WebView2 接口限制。历史合成视频 GPU 结果及其适用范围见 [历史证据](native-rust/README.md#历史证据)。

## 网络、播放与 Spider 边界

Rust 网络层负责连接复用、取消、超时、响应限额和配置本地解密；媒体代理在同一进程的回环地址监听。站点页面与未知 iframe 受同源约束，媒体重定向按目的域重新计算授权头，站点凭据不自动授予外域 CDN。现有 Rust HTTP 默认 client 不等同于旧 Electron 的失效系统代理探测与会话直连兜底；Rust 请求和 WebView2 媒体请求的代理行为仍需按实际网络分别验证。

内置播放支持 HTTP(S) MP4、HLS、FLV / MPEG-TS 和 DASH；DASH 双轨、分段 FLV、字幕转换与历史时间轴有 Rust 合同及限定样本验收，不做本地转码，也不承诺 DRM。RTMP、RTSP、UDP / RTP、BitTorrent、eD2k 和荐片 P2P 均只实现有明确边界的子集，`tvbox://` 传输仍未实现。协议字节校验与媒体识别不等于 WebView2 解码；详见 [媒体与下载协议](native-rust/README.md#媒体诊断与播放联动)。

当前注册 **43 个精确 Spider 类**，`Jianpian` 与 `JianPian` 区分大小写、协议独立。2026-12-05 只读安装缓存盘点保留原 46 个站点行，其中 40 个 Spider 行、28 个精确类均命中 Rust 入口；这只是该快照的注册覆盖，不是全量协议完成率或播放通过率。新核心不下载、转换或执行 JAR / DEX，未迁移行保持原配置并明确返回错误。

仍未完成的主要分支包括 Gulu `server=false` 不透明模板解析、部分 AppGet / AppQi / AppRJ 外部通用解析、`JianPian` 官方站 `parse=1/jx=1`、未知 HHJX / 跨域 iframe、部分直播和下载协议。没有充分协议证据的实现继续列为未完成，不用远程解析、解释器或外部播放器兜底。完整 UI、所有源与 ext 变体、公网账号、硬件、编解码和安装升级矩阵仍需继续验收。

## 开发与验证

需要 Rust 与 Windows 原生构建工具：MSVC 使用 Visual Studio C++ Build Tools / Windows SDK；GNU 使用 MinGW-w64（含 windres）。当前 Rust 编译、资产校验和合同测试不需要 Node、pnpm、JDK、Python 或 `node_modules`。播放库、样式、图标与许可已固定到 `native-rust/assets/` 并内嵌。

在仓库根目录打开 PowerShell：

```powershell
cd native-rust
cargo xtask assets verify
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets --no-default-features -- -D warnings
cargo test --locked --workspace --all-targets
cargo test --locked --workspace --all-targets --no-default-features
cargo xtask build
cargo xtask run --data-dir target/dev-data
```

`TVBox.cmd` / `TVBox-dev.cmd` 直接进入 Cargo；`TVBox-built.cmd` 仅启动已有 debug Rust 程序。开发与验收使用独立数据目录；最后一次无桌面构建可能覆盖同名 exe，UI 验收前重新构建 desktop。更多工具、WebView2 夹具、便携打包和版本校验命令见 [构建与验证](native-rust/README.md#构建与验证)。

v0.1.14 缺陷修复后的历史本机门禁（2026-12-06）：desktop workspace 全 targets 75 套、1,271 项通过，core 74 套、1,169 项通过，均为 0 失败、5 项既有公网诊断显式忽略。6 项搜索 UI、6 项网盘目录 / 下载 UI 和 50 项 xtask 回归均通过，已包含在全量结果内。健康 HTTP 代理长流持续约 125 秒，跨过旧的 120 秒请求总时限。当前 v0.1.16 验证记录见 [Rust 实现文档](native-rust/README.md#v0116-本机验证记录2026-12-13)。

最终源码的两配置格式 / 严格 Clippy、26 项内嵌资产和发布版本校验通过；真实 WebView2 的跨段 FLV、回跳、暂停、历史续播、超分回执与 DASH revision 回归通过。

重构阶段的历史本机门禁记录（2026-12-06，本次缺陷修复前）：

| 检查 | 结果与范围 |
|---|---|
| fmt / 严格 Clippy | fmt、desktop 与 core 两套 workspace 全 targets Clippy 通过 |
| desktop 全 targets | 1,237 通过、0 失败、5 项既有公网诊断显式忽略 |
| core 全 targets | 1,141 通过、0 失败、5 项既有公网诊断显式忽略 |
| 固定资产 | 26 项文件、SHA256、版本与许可校验通过 |
| 真实 WebView2 限定样本 | 双段 FLV 六阶段播放及重挂续播通过；超分 `off/auto` 回执与持久化、DASH 音轨 revision 2→3 和旧 revision 拒绝通过 |
| 固定 15 项公网诊断 | 10 `search_error`、2 `empty_search`、1 `timeout`、1 `url_resolved`、1 `parse_required`；全部 `decodeVerified=false` |

这些记录不等于当前 GitHub Actions、全公网解码、完整 UI、人耳音频、主观画质或全部硬件通过。15 项固定样本不是用户全部订阅分母；地址解析成功不能当作出画，错误或空结果也不能据此断言源永久失效。可重复命令与详细观察见 [本机验证记录](native-rust/README.md#本机验证记录2026-12-06)。

## 项目与发布状态

| 路径 | 用途 |
|---|---|
| `native-rust/src/` | 当前 Rust 核心、Dioxus UI 与播放执行桥 |
| `native-rust/assets/` | 固定版本的媒体库、样式、图标、预设与许可 |
| `native-rust/xtask/` | Rust 开发、校验、便携目录与 ZIP 工具 |
| `native-rust/tests/`、`native-rust/examples/` | 合同回归、源盘点、公网矩阵与 WebView2 夹具 |
| `src/`、`spider-host/`、旧脚本 | 历史 Electron / JVM 实现与行为对照，不是当前入口的运行时依赖 |

主 CI 使用 Cargo 校验固定资产、fmt、两配置严格 Clippy、workspace 全 targets 测试与 release 桌面构建。推送 `v*` 标签会触发便携包构建，输出 ZIP、SHA256 和说明作为 GitHub Actions artifact；发布工作流本身不创建 GitHub Release，正式 Release 资产需从已校验产物单独发布。Rust 原生安装、卸载、签名和自动更新尚未完成。

旧版变化与历史安装记录见 [CHANGELOG](CHANGELOG.md)；当前实现和验收边界以 [Rust 文档](native-rust/README.md) 为准。[重构研究](native-rust/REFACTOR_RESEARCH.md) 保留重构开始时的调查与决策背景，其中“当前状态”是当时快照。

## 许可

项目使用 [MIT](LICENSE)。FSR 1 EASU / RCAS 着色器来自 [SharpView 固定提交](https://github.com/skateddu/sharpview-fsr-video-upscaler/tree/e5e7b56755d123c076ce1c6eb0605721f0027c48/src/core/shaders)，源自 [AMD FidelityFX FSR 1](https://github.com/GPUOpen-Effects/FidelityFX-FSR)，保留 [SharpView MIT](licenses/SharpView.txt) 与 [AMD MIT](licenses/FidelityFX-FSR.txt) 声明。当前资产来源和逐文件摘要见 [资产清单](native-rust/assets/manifest.json)；便携工具收录 Rust 依赖与播放组件许可。用户自行添加的配置与内容不属于本项目发布资产。
