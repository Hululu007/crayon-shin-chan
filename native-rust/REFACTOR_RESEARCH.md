# 影视项目全量 Rust 重构研究

研究日期：2026-12-04。基线：本地 `main`，提交 `6fdf540`，应用清单版本 `0.1.13`。

> 历史基线说明：本文保留 2026-12-04 的研究证据、源码位置与当时状态。2026-12-05 已开始实施；最新实施能力、验收边界与未完成项见 [README](README.md)，不能把下文的「尚未实施」或旧行号当作当前源码状态。

本轮交付研究与实施设计，不代表重构已经实施。已读取现有 Rust、Electron/TypeScript、Java Spider、构建和测试代码，并查阅官方文档及相关项目源码。三个子代理分别以 `gpt-6.1-sol`、`max` 参数启动，研究核心、UI 和 Spider；主代理负责播放边界、方案汇总和核对。

## 1. 结论与不可放宽的边界

按用户指定的三层继续重构。最终交付中，除明确保留的播放与 WebGL 渲染部分，应用业务实现全部使用 Rust。当前项目已经有大量真实 Rust 实现，下一步应在实读基础上完成剩余迁移、接口重整和完整性验收；不为“重构”机械重写已经正确的 Rust 算法。

| 层 | 最终职责 | 允许的实现 | 不合格的替代方案 |
|---|---|---|---|
| 原生核心 | 网络、代理、缓存、订阅、多仓、源适配、Spider API、解析、存储、AI、播放进度、重试、超分策略、桌面生命周期 | Rust | Rust 启动 Java、Python、Node、FFmpeg、mpv 或远程业务服务来完成原本应迁移的逻辑 |
| UI | 首页、分类、搜索、详情、播放页外围、直播、收藏、历史、源管理、解析管理、全部设置与弹窗 | Rust / Dioxus `rsx!` | 遗留 React 页面、TS 状态仓库、手写 JS 控制非播放页面业务 |
| 播放内核 | ArtPlayer、hls.js、mpegts.js、Shaka 的媒体适配，视频元素、WebGL 图像渲染、受控媒体事件 | 用户指定保留的 JS + WebGL，通过版本化 bridge 与 Rust 通信 | 在播放器脚本中继续加入订阅、AI 请求、历史保存、选源重试和超分策略 |

执行原则：困难的部分登记为未完成并继续实现 Rust 方案；不通过“保留 Java 兜底”“删掉困难源”“把不支持改名为已迁移”来通过验收。

### 1.1 必须公开的技术边界

- Dioxus Desktop 的 Rust UI 仍经 Wry/WebView2 呈现，框架自身有 JS interpreter。Rust 编写全部业务 UI，不等于重写浏览器，也不等于运行时绝无 JS。该事实来自锁定版本的官方说明与源码 [S1][S12]。本项目锁定 Dioxus Desktop 0.7.10、Wry 0.53.5、Tao 0.34.8、webview2-com 0.38.2；方案以这些版本为准，不假定升级后才有的接口。
- Windows 的 WebView2 是本方案已有的平台前提，不是用于逃避业务迁移的 Java/Node 侧车。它自身可能有浏览器、渲染器和 GPU 进程，不能承诺整个程序只有一个操作系统进程 [S3]。
- 用户已明确保留 WebGL；GPU shader 和播放器资产必须列入明确的渲染资产白名单。JSON、图片和静态样式是资源，不得借资源名义藏入可执行的源业务代码。
- 系统DLL、WebView2、编译器/链接器以及明确保留的媒体/WebGL层属于公开的平台或播放边界，不能借此扩大业务语言例外。原生核心所用的非系统业务/算法库同样受Rust约束；Rust FFI包装非Rust实现不能算迁移。若把系统浏览器和编译器本身也要求重写为Rust，则会与指定的Dioxus Desktop/WebView2、JS/WebGL路线冲突，不能虚称两者同时达成。
- Rust 编写 JVM/JS/Python 解释器，再执行原语言的站点业务，也不能自动算业务已经迁到 Rust。

## 2. 当前真实状态

| 项目部分 | 实读结果 | 对本次目标的判断 |
|---|---|---|
| 原生入口与服务 | `native-rust/src/main.rs`、`lib.rs` 及网络、配置、存储、目录、AI、进度等模块已有 Rust 实现 | 可复用；需要逐行为对照，不能只按文件扩展名判定等价 |
| 业务 UI | `ui.rs` 的 `Page` 已包含 Home、Browse、Search、Live、Library、Sites、Settings、Detail 和 Player 等路由 | 已有迁移基础；仍需全页、全状态和桌面实机验收 |
| Spider | `spider.rs:274–329` 仍查找/启动 Java；`588–608` 运行 dex2jar；`654–660` 调用 FishGuard Java 桥 | 目前是 Rust 管理外部 Java 宿主，未满足目标 |
| 超分策略 | `ui/super_resolution_policy.js:2–130` 实现预算、档位、预热、冷却、升降档和探测 | 是需要迁到 Rust 的真实业务逻辑 |
| 超分执行 | `ui/super_resolution.js` 管理视频帧、WebGL 纹理、shader、GPU query 和资源释放 | 按渲染白名单保留；去除策略所有权 |
| 播放 bridge | `ui/player_bridge.js` 负责媒体库适配；`ui/runtime.rs` 接收事件并调用 Rust `Playback` | 方向正确；需形成类型化、版本化协议，收拢散落脚本 |
| 外部播放器 | `player.rs:246–255`、`mpv.rs` 启动外部播放器并通信 | 严格无外挂目标下不能保留为生产播放路径 |
| 非播放 JS | `ui.rs`、`home_search.rs`、`live_library.rs`、`widgets.rs` 有滚动、确认、复制等 `document::eval` | 非播放业务/桌面操作应改为 Rust/Dioxus 或 Rust OS API |
| 资源依赖 | `ui.rs:27–41` 引用旧 `src/renderer` CSS 和 `node_modules` 播放资产 | 还不能脱离旧前端目录独立构建 |
| 打包与 CI | `package.ps1` 复制 JRE/Java/dex/unidbg，并调用 Node/NSIS；主 CI 仍有 TS/Electron/Java 任务 | 需要连同工程工具链一起迁移 |
| 加密配置 | `config.rs:437–453` 的特定密文路径向远端解密 API POST 配置内容 | 仍依赖外部业务处理，需在 Rust 本地完成，不能漏审 |

初始 `git status --short` 只有既存的 `?? native-rust/target/`。本研究不清理、移动或重建该目录，不读取用户私有配置中的凭据，也未向公共检索工具发送私有代码或订阅 URL。

### 2.1 全部 31 个旧核心服务的对应清单

旧路径前缀为 `src/main/services/`，Rust 路径前缀为 `native-rust/src/`。下表“已有”只说明实读到业务实现，不表示本轮测试通过，也不代表已逐字段证明等价。

| 旧服务 | 现有 Rust 对应 | 迁移重点 |
|---|---|---|
| store.ts | storage.rs:31–179 | 原子写、坏文件、内存/磁盘一致性、多实例写冲突 |
| settings.ts | storage.rs:182–204 | 默认值、递归合并、未知字段、密钥保护 |
| library.ts | storage.rs:207–317；playback.rs | 收藏历史身份、同集进度保留、分组仅属展示 |
| sources.ts | sources.rs:36–318 | CRUD、同步、raw/revision；统一取消和总 deadline |
| sites.ts | sources.rs:470–557；diagnostics.rs | 覆盖、顺序、去重、检测；识别与可用分离 |
| localSites.ts | sources.rs:352–469 | 手动源CRUD、API去重；规范化不得无意丢字段 |
| tombstones.ts | sources.rs:320–350 | 同步后已删除源/站点不得复活 |
| presets.ts | presets.rs:5–79 | 本地预设、远程记录、初次导入状态 |
| config.ts | config.rs:178–374,408–456 | TVBox类型、相对资源、headers/ext和能力判断 |
| configPayload.ts | config.rs:375–456 | JSON5/BOM/图片尾已有；远程解密必须本地Rust重写 |
| multirepo.ts | config.rs:459–481；sources.rs:245–270 | 子仓基址、部分成功、循环/深度/总资源预算 |
| http.ts | http.rs:40–231 | client、编码、取消、重定向；按用途细分大小上限 |
| headers.ts | sources.rs:547–556 | 默认UA、订阅规则、站点header的覆盖顺序 |
| mediaHeaders.ts | media.rs:209–255 | origin授权/TTL、重定向重新计算敏感头 |
| proxy.ts | http.rs:41–48；media.rs:198–206 | 尚无旧版失效系统代理的同等会话兜底策略 |
| cms.ts | cms.rs:11–240 | JSON/XML、列表、线路和字段归一化 |
| cmsApi.ts | catalogue.rs:57–132 | 详情缓存、revision、带取消请求共享语义 |
| htmlRules.ts | html_rules.rs:21–170 | CSS选择器、属性fallback、相对URL、规则兼容 |
| search.ts | catalogue.rs:45–55,145–306；dedupe.rs | 逐站进度、取消、去重、排序、健康统计 |
| detail.ts | catalogue.rs:308–369；cms.rs:194–239 | 统一adapter；详情接入上层取消和总deadline |
| category.ts | category.rs:145–420 | 树/分桶、filters、分页、渐进结果 |
| home.ts | catalogue.rs:398–584 | section顺序、渐进显示、单栏目失败不阻塞全页 |
| health.ts | health.rs:12–105 | 评分、冷却、有界样本、批量写；取消不记源失败 |
| audit.ts | diagnostics.rs:77–139 | 分类/搜索/详情审计；浅探测不等于成功解码 |
| live.ts | live.rs:61–281 | M3U/TXT、分组、多源、revision缓存 |
| liveHealth.ts | live.rs:283–340,450 | 有界探测和缓存；是否出画单独记录 |
| streamResolve.ts | live.rs:383–447及后续；media.rs:966 | 专站实时地址/headers/签名，需真实协议验证 |
| parse.ts | media.rs:37–190,375–733 | URL提取、跳转、解析器和预算；不偷偷执行网页JS |
| spider.ts | spider.rs:251–677及后续 | 缓存/调度已有Rust，执行语义必须逐源重写 |
| player.ts | player.rs:85–262；mpv.rs | 外部发现/启动/IPC路径必须退出严格目标产品 |
| ai.ts | ai.rs:15–169；ui/detail_player/ai_summary.rs | 请求/抽帧计划/取消已有Rust；provider能力和预算验收 |

共享层：`src/shared/url.ts` → `config.rs` URL规则；`liveUrl.ts` → `live.rs/http.rs`；`siteLabels.ts` → Rust UI映射；`ipc.ts` → Rust直接调用及媒体bridge；`types.ts` → 需要完善的Rust领域模型。旧 `src/core/dedupe`、health、source检测分别对照 `dedupe.rs`、`health.rs`、`config.rs`。

### 2.2 已证实的差异与必须补足之处

- 代理策略：旧 `proxy.ts:57–73` 检查系统代理链中的端口，失效时仅将当前 Electron 会话改直连；现有 Rust client 的默认代理支持不等于这套行为。需要同时检查 Rust HTTP 与 WebView 的媒体/海报请求，不能修改用户全局代理作为替代。
- 数据发现：旧 `src/main/index.ts:82–94` 有默认 userData 到 data 的有限复制；Rust `main.rs:16–42` 支持显式目录与默认 exe/data，但没有同等自动发现路径。旧版静默忽略迁移失败的行为不应照搬。
- 远程解密：现有 `config.rs:24–25,437–453` 检测一类 `2423` 开头密文并提交远端服务；应收集获授权格式/向量后以 Rust 实现真实算法，保留本地解码结果验证。仅替换 HTTP client 或转发服务地址不算迁移；格式/密钥尚不清楚的部分继续列未完成。
- 取消与期限：搜索已有取消机制，但详情、同步、多仓等存在独立 token 或未贯穿的取消边界；24秒解析软预算不等于每层共享的硬 deadline。
- 缓存语义：`cache.rs:70–89` 当前按插入时序剔除，不能称LRU；`95–124` 有共享future基础。新增字节预算和generation，明确取消/清空/旧revision回填规则。
- 存储线程：同步fsync和文件I/O不能卡住UI线程；进程内Mutex不能当跨进程数据锁；原子写失败须向用户报错。
- 既有边界：旧 `parse.ts` 本身也未实现真实浏览器型 `type=0` 嗅探。因此它是既有能力缺口，而非已经证实的Rust迁移回归；若纳入目标，须用Rust实现所需协议，不能把网页脚本藏进播放白名单。

## 3. 推荐的完整架构

### 3.1 边界和依赖方向

Rust 桌面入口创建 `AppServices`；Dioxus 页面直接调用 Rust 应用服务，通过类型化命令和事件与播放器交互。媒体代理继续在同一 Rust 进程中运行，不另起 Node/Java 服务。

依赖方向固定为：Dioxus UI → Rust 应用服务 → Rust 领域模块/基础设施；播放 JS 只通过 PlayerPort 接口交换白名单消息，不反向获得通用业务调用权限。

不必第一天拆出十几个 crate。先在现有包内形成以下模块边界，再按编译与测试需要将 core、desktop、player-contract、xtask 分包：

| Rust 模块 | 拥有的状态与规则 | UI/播放层能拿到什么 |
|---|---|---|
| domain / model | SiteId、VodId、EpisodeKey、MediaKind、错误、能力和配置版本 | 可序列化的专用 DTO |
| application | 搜索、导入、同步、选线、播放、取消、关闭流程 | 用例结果与有界事件流 |
| net | HTTP client、代理策略、Cookie、请求头、重定向、超时和限额 | 内容结果或不透明资源 ID |
| source / spider | 原生站点适配器、声明式规则、能力声明、结果归一化 | 首页/分类/搜索/详情/播放结果 |
| cache / storage | 缓存键、TTL、容量、原子写、设置、收藏历史、迁移 | 脱敏视图和操作结果 |
| media / playback | 媒体检查、请求授权、代理、播放 session、续播、重试和最终保存 | PlayerCommand / PlayerEvent |
| ai / danmaku | AI 请求、抽帧计划、取消；弹幕搜索、解析、去重与选择 | 摘要、进度和规范化弹幕数据 |
| sr_policy | 采样有效性、GPU 预算、升降档、预热和冷却 | 带版本的渲染指令 |
| desktop | 窗口、剪贴板、对话框、文件选择、导航与权限保护、安装入口 | Rust 方法，不暴露任意执行接口 |

`serde_json::Value` 保留在第三方原始输入、兼容层和未知扩展字段处；内部关键模型、错误和 bridge 不再以任意 JSON 互相猜字段。不要因类型化丢失旧配置的扩展字段。

### 3.2 网络、缓存与后台任务

继续复用现有 Tokio、reqwest、axum、CancellationToken 等 Rust 实现，不引入另一套网络宿主。现有 `http.rs` 已实现网络 client，`media.rs:734–760` 已在 `127.0.0.1:0` 启动进程内媒体代理。

需要形成统一规则：

1. 每个用户操作有 request ID、来源版本与子取消令牌；切页/改关键字后，旧结果不可回写新页面。
2. 全局并发、每源并发、排队上限、超时和重试预算分开；自动重试只用于允许重试的操作，不在 UI 和媒体库两侧重复重试。
3. 单次响应、解压后数据、图片、清单和缓存字节有上限；大媒体流背压转发，不先完整读入内存。
4. 缓存键包含源身份、影响结果的设置版本和分页/筛选条件；负缓存和成功缓存分开，源更新后精确失效。
5. HTTP 媒体代理只在回环地址监听，不把请求头、Cookie 或 AI Key 传给播放器。后续使用 media ID/会话授权表控制目标；DASH 子资源需要显式受控授权或按 base URL 规范解析，不能简单拒绝所有新子 URL 导致播放回归。
6. 局域网直播/本地订阅属于有意使用场景，不能一刀切阻止全部私网；应区分用户显式配置的目标、任意网页触发的请求和重定向越权。
7. 进程退出时取消并回收任务和监听器；“窗口隐藏”不等于进程退出。

### 3.3 存储、设置与旧数据

现有 `storage.rs` 的 JSON 原子写和兼容基础可以保留。此次不为了重构引入 SQLite C 库或额外数据库服务。

迁移顺序：只读识别旧/新目录 → 目标已有文件优先 → 对确定且无冲突的旧来源自动迁移，多候选/冲突时再让用户选择 → 备份（最多2代）→ 读取旧格式 → 转换并校验 → 临时文件原子替换 → 标记版本。迁移须幂等，任意失败保持旧数据可用并允许重跑；不能在启动失败时偷偷新建空库覆盖收藏历史。

播放会话/续播身份必须区分同一 URL 的不同剧集；磁盘历史仍以 `siteKey::vodId` 为主键，每源每影片一条最近进度，保留 `lineIndex/epIndex` 和现有200条上限，不改成每集一行。按片名分组仅属展示。设置、sources、sites、local-sites、favorites、history、health、live-health、parses、parse-stats、tombstones、bundled-sources、bundled-remote-sources 及预设文件引用要分别验证。密钥保护优先用 Rust 调用 Windows 原生能力，播放器 bridge 绝不接收整个 settings 对象。设置页面编辑密钥时，仍需承认密码输入控件短暂接触明文，不能承诺 WebView 从不接触用户输入。

### 3.4 AI 与弹幕

`ai.rs` 已是 Rust 请求实现；抽帧计划、进度、取消、模型/端点选择和费用相关请求次数全部由 Rust 控制。用户配置的 AI HTTP API 是已要求的功能，不能扩展为把源解析、爬取或核心业务托管到远程服务。

现有 `detail_player/ai_summary.rs` 已由 Rust 规划抽帧，JS 操作 video/canvas；应将散落 CAPTURE 脚本收拢为播放 bridge 的 `CaptureFrame`/`RestoreCapture`。抓帧的 seek/恢复、取消、尺寸/数量/总字节上限、失败与原播放进度保护均需要契约。不得用 FFmpeg/Python 抽帧兜底。

弹幕搜索、API、XML/JSON 解析和导入业务留在 `danmaku.rs`。现有第三方 JS 弹幕插件超出用户点名的四个播放器库；默认将弹幕排布与调度迁到 Rust，仅通过现有播放渲染接口显示。若保留该插件，必须先单独确认它是否属于允许的播放渲染例外，不能自行扩大白名单。

## 4. Spider：完整重构的主要工程

### 4.1 不能再把进程管理当 Spider 迁移

当前链路是 Rust → `java.exe` → `host.SpiderHost` → jar/class；DEX 先经 dex2jar，部分 native 逻辑经 FishGuardBridge/unidbg。即使把启动命令藏进 Rust crate，仍不符合本次目标。

现有 Android shim、解密辅助和容错实现也不能当作完整 Android/JNI 环境。每个源是否真正可用，必须看行为与返回数据，而非是否成功导入 class。

### 4.2 目标：Rust 原生 SourceAdapter

保持用户可见的 Spider 能力，重写实现：初始化、`home`、`homeVideo`、`category`、分页 `search`、`detail`、`player`、受控代理，以及每个原源确实需要的 `action/live/destroy` 等扩展，都经统一 Rust API 返回规范化模型。不能把源原有能力缩成五个入口后宣称等价。源适配器以 Rust 随程序构建；规则源仅加载受限声明式数据，不能包含 JS/Python/Lua 等业务程序或任意命令。

每个适配器声明能力、参数 schema、适配器版本、稳定 ID、域名权限、资源预算和测试 fixture。源码可获得时，在许可允许的范围内重写行为；仅有二进制时，基于合法可用的协议与可复核输入输出补齐实现。没有足够证据的源登记为未完成，不伪造可用性。

| 源形态 | 严格 Rust 处理路线 | 完成条件 |
|---|---|---|
| 标准 CMS / JSON / XML | 复用 Rust CMS 与配置解析器 | 全链路 fixture + 授权真实源验证 |
| HTML / XYQ / XPath 类规则 | Rust 解析 HTML、选择器、URL 和可表达的受限声明式步骤；不得把脚本/私有加密当数据透传执行 | 对照旧行为覆盖分类、分页、分集、媒体结果；超出子集的规则另写Rust，未实现仍阻止验收 |
| 普通 Java Spider | 将具体站点业务改写为 Rust 原生 adapter | 逐源行为矩阵通过，生产路径不执行 jar |
| 依赖 Android API 的源 | 直接以 Rust 实现所需网络、状态、时间和签名规则 | 正确性基于实际协议，不重造假的 Android 成功返回 |
| 依赖 native/ARM 库的源 | 分析其必要功能后以 Rust 重写；不把 C 模拟器/外部 native 当迁移结果 | 已知向量、真实协议和全链路通过；未知部分仍属未完成 |
| JS/Python Spider | 逐源改写 Rust，不能嵌入解释器继续执行脚本 | 与其他源相同，不因原语言不同缩减验收 |

### 4.3 原 jar 任意兼容不能凭库名承诺

Rust JVM、DEX reader、ARM emulator 是不同能力；能解析文件不等于能执行，能执行少量字节码不等于有 Java 标准库、Android、JNI、TLS、反射、类加载和 native 行为。带 `-rs` 的项目也可能绑定 C 引擎。

本方案不选择“Rust JVM 继续执行 Java”作为满足仅 Rust 业务要求的捷径。即便VM或CPU emulator本身全Rust，继续执行原Java字节码或原生SO仍不构成站点业务Rust重写。若将来另行要求不改任何第三方 jar 且完全兼容，那是需要重新界定业务语言约束的独立目标；它并不被本报告当作已解决。

### 4.4 逐源迁移台账与真正的门槛

台账以原始站点身份及其 `ext`/配置变体为单位固定分母，不能仅按adapter或class合并。对每项记录：稳定 ID、来源/许可、旧类型、初始化/home/homeVideo/分类/分页搜索/详情/player/proxy及实际扩展能力、Rust adapter、fixture版本、真实验证时间、故障分类和回归证据。公开报告只留脱敏 ID/host，不写私有订阅或凭据。

必须分开计数：已识别、已迁移、契约通过、真实链路通过、源站不可达、待实现。当前 `sources.rs:268` 的 `usableSiteCount` 根据 `unsupported` 字段计数，`config.rs:276–304` 主要识别输入形态，这不能当“真实可播源数量”。现有 `spider-tests/cases.json` 的固定样本也不是用户订阅全量。

目标集合包括原先启用/可用且要求保留的全部源及配置变体，只能由用户明确调整范围，不能由实施者因困难缩减。Java 生产路径只能在全部目标能力有 Rust 对应实现并通过约定矩阵后删除；在开发过程中用于对照的旧实现不得进入最终产品，也不能作为运行时兜底。没有完成的源仍然阻止“全量重构完成”结论。

### 4.5 候选运行时核查结果

候选项目以本轮读取的固定提交为证据；没有在本机编译或作为Spider运行。

| 候选/规范 | 读到的真实边界 | 对本方案的用途 |
|---|---|---|
| rjvm，`201a6b1` | 作者定位学习用最小JVM7，非生产，缺线程/反射/I/O等；使用OpenJDK类 [S6] | 不能替换现宿主 |
| Ristretto，`d544e96` | Rust VM候选，标准运行类基于Corretto，未实现native会失败 [S7] | 可以研究文件/语义，不作为业务迁Rust的捷径 |
| dexparser，`a5a976b` | 解析DEX格式 [S8] | 若确需迁移盘点，可研究静态读取；不提供执行兼容 |
| unidbg-rs，`2a07acd` | README/Cargo依赖Unicorn等，需要C/C++工具链 [S9] | 名字带rs不等于全Rust，不选为严格目标后端 |
| JVMS/DEX/JNI/Android ABI | class/DEX格式、执行、类库、Android API、JNI和ARM ELF是不同层 [S10] | 定义迁移需要盘点的行为，不能只做解包/指令数量统计 |
| FongMi Spider接口，`e296b59` | 除五个基本内容方法还有action/proxy/live/destroy等扩展，参考仓库许可证需核对 [S11] | 每源声明实际所需能力，不将本地小接口当全部生态规范 |

本地Android shim也需按真实语义处理：16个Java文件只提供有限替身；`Handler.postDelayed`直接同步执行，部分FishNative/FishCrypto方法透传或直接放行。不能将这些占位行为逐字翻译Rust后称正确实现。复杂加密必须有真实向量和协议证据；缺少材料的源仍阻止该项验收。

## 5. 播放层：保留内核，收回全部业务所有权

### 5.1 bridge 不是一个 mjs 文件就已经定义好

`scripts/player-bridge-contract.mjs` 当前是 Node 测试文件，读取 `player_bridge.js` 与 `runtime.rs` 的桥接片段验证行为；实际产品桥在后两者。已有 28 个显式 test 声明覆盖多媒体引擎、旧 session、销毁、DASH 和超分等场景，但本轮没有执行，不能写成 28 项通过。

建议增加 Rust 拥有的协议类型作为唯一权威：版本、request ID、session ID、单调序号、媒体身份、命令/事件种类、可选超时及有界 payload。旧/未知版本、未知命令、过大数据、非有限数值、迟到消息必须可观测地拒绝。

| 方向 | 消息 | 谁做决定 |
|---|---|---|
| Rust → JS | Create / Load / Play / Pause / Seek / Destroy | Rust 决定媒体、会话与生命周期；JS 执行播放器 API |
| JS → Rust | Ready / Metadata / Position / Ended / Error / Destroyed | JS 报事实；Rust决定续播、下一集、重试与持久化 |
| JS → Rust | Levels / Tracks / Capabilities | JS 报媒体库能力；Rust保存用户选择和策略 |
| Rust → JS | SelectQuality / SelectAudio / SelectSubtitle | Rust校验并发出命令，JS映射对应媒体库 API |
| Rust ↔ JS | CaptureFrame / FrameResult / RestoreCapture | Rust定采样与取消；JS只执行 video/canvas 操作 |
| JS → Rust | RenderSample | JS采集尺寸、fps、丢帧、GPU query 和状态 |
| Rust → JS | ApplyRenderPlan | Rust给档位、预算/计划版本；JS只执行渲染 |

优先使用 Dioxus Eval 的结构化 send/recv，而非在多个页面 `format!` 拼接不同 JS。固定 JS adapter 可以保留必要的媒体 API 映射，不能暴露通用 eval、文件、任意网络、启动程序或整个核心服务 [S2]。

### 5.2 超分策略完整迁移

将 `super_resolution_policy.js` 迁为 Rust `sr_policy`，逐项保留现有有限值检查、单调时间、分辨率/fps 上限、预算、冷启动、测量可信度、丢帧窗口、档位变化、预热、冷却、关闭及重探测规则。保留五种用户模式，禁止换成只有一个布尔开关。

不每帧跨 IPC 等待 Rust：JS 逐帧渲染并持有最近已确认的渲染计划，按有界频率聚合指标交给 Rust；分辨率变化、暂停、隐藏、销毁和 context loss 立即报告并执行必要的安全停绘。安全停绘是渲染执行保护，性能升降档仍由 Rust 决定。初始计划和计划过期行为须保守、可测；不在等待策略时阻塞解码或音频。

WebGL timer query 结果异步可用，`GPU_DISJOINT_EXT` 为真时结果不可用，不能用 CPU 提交耗时假装 GPU 用时。规范要求给事件循环返回机会，不允许忙等 query [S4]。

用现有 JS policy 的输入/输出向量作为迁移对照数据；最终状态机测试和断言用 Rust 编写。策略测试与真实 GPU 画质/功耗/掉帧测试分开。

### 5.3 外部播放器与编码能力

按本次最严的无外挂边界，不能保留 mpv/VLC/PotPlayer、libmpv、FFmpeg 或 GStreamer 作为播放兜底。其“启动外部播放器”这一动作本身与禁止外部程序存在语义冲突；必须在迁移台账显式处理，不能既承诺完全保留该动作，又声称无外挂。

HTTP(S) HLS/FLV/TS/DASH 等沿现有播放器层验证；音视频 codec、容器、DRM 与 MSE 能力逐项实测。地址后缀被识别，不代表浏览器可以解码。RTSP/RTMP 或特殊容器若仍属目标能力，应在 Rust 实现相应协议、解复用/转封装，必要的编解码也须符合约束；不得暗中落回外部播放器，也不能未经验证承诺所有协议和编码。

媒体头、Range/206、重定向后的清单基址、字幕/音轨、直播断线和切线都要进入矩阵。不要为隐藏限制而将错误提示统一改成“换源试试”。

## 6. UI：全页完成而非首页展示

全部业务页面以当前 Rust Dioxus 实现为基线，与旧 Electron 页面逐行为对照。首屏可见只是开始，必须覆盖加载、空态、失败、取消、切页、筛选、分页、编辑、删除、持久化和重启。

| 页面/组件 | 已有 Rust 位置 | 必须完成的行为验收 |
|---|---|---|
| 首页 | ui/home_search.rs:7,122,128 | 渐进栏目/顺序、继续观看、失败栏目、源状态、取消 |
| 分类 | ui/home_search.rs:154及Search的browse分支；category.rs | 分类树/筛选、跨源结果、分页、滚动加载、失败重试 |
| 搜索 | ui/home_search.rs:252 | 键入/提交、去重、源筛选、进度、旧请求隔离 |
| 详情 | ui/detail_player.rs:94 | 元数据、收藏、多源/线路/剧集、默认选择 |
| 播放外围 | ui/detail_player.rs:180,222；runtime.rs | 同URL切集、续播、下一集/选线、销毁、音轨字幕、错误恢复 |
| 直播 | ui/live_library.rs:50,182 | 分组/搜索、多线路、探测、换台、取消、全屏 |
| 收藏/历史 | ui/live_library.rs:247,270,279 | 分组、续播、取消收藏、清空、删除、重启保持 |
| 影视源管理 | ui/sites_settings/sites.rs:22,112,177,194 | 过滤、排序、启停、手动源增改删、检测、迁移状态 |
| 订阅/多仓设置 | ui/sites_settings/config_settings.rs:4,47 | 导入、同步、部分失败、编辑、移除、墓碑与预设 |
| 解析设置 | ui/sites_settings/parses.rs:25 | 增删、顺序、测试、结果和统计 |
| 一般/AI设置 | ui/sites_settings/preferences.rs:4,36 | 外观与持久化、AI字段/能力、敏感值、数据目录 |
| 弹幕/AI面板 | ui/detail_player.rs:311；detail_player/ai_summary.rs | 搜索/导入/空/错/取消、抽帧恢复、摘要展示，不引外语业务 |
| 导航/公共组件 | ui.rs；widgets.rs | Sidebar/TopBar、卡片、海报、图标、toast、对话框、剪贴板、键盘/焦点 |

UI Rust 层持有路由、表单、筛选、用户选择与展示状态；核心拥有副作用和跨页面任务；播放器只拥有媒体/渲染对象。移除散落的非播放 JS，分别使用 Dioxus 可用事件/元素能力或 Rust 原生窗口/剪贴板/对话框能力。不能假定每个 Web API 都有同名 Rust 桌面 API；锁定版本不支持时先实现受控 Rust 平台适配再验收。

### 6.1 手写业务 JS 的逐项去向

| 当前调用点 | Rust迁移方式 | 保留的验收语义 |
|---|---|---|
| ui.rs:140 导航后滚动 | 持有内容容器MountedData，使用框架scroll | 切页正确归位，不误动播放器 |
| ui.rs:255–264 主题/密度 | rsx!根容器style/data属性绑定，调整静态CSS作用域 | 设置即时生效、保存/撤销与重启一致 |
| home_search.rs:405–443 滚动监听 | rsx! onscroll、Rust加载门控/取消、MountedData测量 | 不重复取页、旧批次不回填；保留可访问的加载更多按钮 |
| live_library.rs:171 频道滚动 | onmounted保存目标元素，以Rust任务调用scroll_to | 切台后目标可见，离页任务失效 |
| widgets.rs:85–101 confirm/clipboard | Rust modal或rfd确认、Rust系统剪贴板 | 取消不删除；复制/权限失败明确展示 |
| 播放页散落eval/AI抓帧 | 版本化PlayerCommand，固定桥执行媒体操作 | 快速切集、取消、晚到事件和恢复位置正确 |
| player_bridge.js:46–112,167–193 自写菜单/选中状态 | 音轨/字幕/超分产品菜单和用户选择改为Rust rsx! | 库只提供能力和执行API，设置不存第二份 |

锁定dioxus-html 0.7.10源码有 `get_scroll_offset/get_scroll_size/get_client_rect/scroll_to/scroll/set_focus`，可作为上述滚动/焦点的Rust作者接口 [S13]。框架内部仍可能通过其解释器操作DOM，不能把“无手写业务JS”误报为“绕过WebView”。

Dioxus只管理播放器空宿主及外围overlay，ArtPlayer/WebGL管理宿主内部；不让双方重建同一子树。弹幕时间轴/轨道调度由Rust持有，rsx! overlay与合成器执行动画；需实测高密度、seek、倍速、暂停和全屏共同容器，不以性能难题为由把业务退回JS。

### 6.2 窗口、关闭与权限必须在Rust接管

保留现有Tao原生标题栏、窗口尺寸/最大化和全屏行为；键盘焦点与输入框不能被播放快捷键抢占。关窗沿同一Rust状态机执行一次：失效旧会话/取消任务 → 有界snapshot → 保存最近确认的进度与正常窗口尺寸 → 回收媒体/任务/监听 → 退出。现有snapshot的2秒上限不代表整个退出流程已有总预算；强杀与系统关机另做持久化边界测试。仓库未读到托盘注册，不能把新增托盘当原功能已迁完成。

安全验收包括：远程标题/海报/HTML不能成为脚本；不可信页面不能进入带bridge权限的主WebView；外链、新窗口、frame导航、下载、camera/mic/geolocation等能力分别受控。**锁定Dioxus 0.7.10的webview.rs:370–392会先对HTTP/HTTPS/mailto调用默认webbrowser::open，之后才可能调用用户navigation handler**；只加 `with_navigation_handler(|_| false)` 不能证明拦住外部打开 [S14]。

该版本Config没有通用 `with_webview_builder/with_permission_handler`，不能照搬Tauri接口。可用接点是DesktopService公开的webview/window与Wry Windows COM扩展；需要在Rust UI线程正确安装/卸载NavigationStarting、FrameNavigationStarting、NewWindowRequested、PermissionRequested、下载等处理，核实初次加载时序，必要时对锁定框架的Rust集成层作最小补丁，保证策略先于默认opener [S14][S15]。这些接口的存在已核查，但本轮未编译或实测COM接线，不能写成已完成安全隔离。

每条消息校验来源、结构与能力；不给通用代理或host object。不应一刀切关闭脚本/IPC而破坏Dioxus与已允许的媒体内核；CSP需与当前框架内联解释器、本地资源和通信通道一起测试 [S16]。

## 7. 构建、测试与分发也迁到 Rust

### 7.1 先解除旧目录依赖

- 将允许的预编译播放 JS/shader、图标和样式放到独立资产目录，记录版本、原始来源、校验哈希与许可证，不再从 `node_modules` 或旧 React 目录 include。这只是搬移用户明确允许的播放资产，不是新增 JS 业务。
- 正式构建使用 Cargo；用 Rust `xtask` 承担资源完整性、许可证、版本一致性、包清单、哈希、验证与必要的工具调度。
- 将 `.mjs` 业务契约和 guard 的断言迁到 Rust。bridge 集成测试通过 Rust 测试程序驱动实际 WebView 中允许的播放脚本，不引入 Node、QuickJS或额外嵌入的独立V8测试宿主作为最终必需依赖；系统WebView2自身的引擎属于前述平台边界。
- Windows 安装/卸载逻辑也迁为Rust程序，使用 Windows API 创建快捷方式/卸载项并保留 data；不能以 Rust wrapper 调 NSIS/WiX/PowerShell 算完成。先证明干净机器安装、升级失败恢复和卸载保数据，再替换现有分发。
- CI 编排文件是平台描述数据，业务验证与打包程序为 Rust。Rust 编译器、链接器、Windows SDK 与 WebView2 的平台依赖必须公开列出，不能将“无需 Node/Java”写成“零系统工具依赖”。

具体工程替换还需保持现有职责：

| 现有入口 | Rust最终承担的职责 | 不能丢失的检查 |
|---|---|---|
| scripts/build.ps1 | xtask以argv调用cargo，解析JSON artifact和metadata | target/架构、CARGO_TARGET_DIR、Unicode路径、真实退出码、WebView2 loader哈希 |
| package.json / Node许可证收集 | Cargo版本单一真源、Rust读取固定媒体资产manifest并收集许可 | 版本一致、媒体发行产物版本/来源/SHA256、内嵌依赖NOTICE |
| package.ps1 / installer.nsi | Rust ZIP/清单/hash与用户级安装卸载 | 中文/空格路径、升级回滚、快捷方式/HKCU卸载项、保留data、阻止越界解包 |
| Node/Electron smoke与mjs guard | Rust harness驱动真实Dioxus/WebView2，Rust离线HTTP夹具 | 旧用例逐条映射；bridge stub不替代出帧/窗口实测；测试注入不进生产包 |
| 旧JS/JRE载荷定位 | Rust包内容与进程链检查 | 无Node/Java/外部播放器、无用户data/session/秘密；只含白名单资产 |

建议入口形态为 `cargo run --locked -p xtask -- <任务>`，这是待实现接口，本轮没有创建该命令。日常构建直接使用固定并核验的播放发行资产，无需npm编译；更新资产单独经Rust命令执行。不能把会调用NSIS/WiX的打包crate称为纯Rust安装器；自建Rust安装卸载及失败恢复仍需独立实现和审查。现有Rust build.rs使用的winresource也依赖平台资源编译器；WebView2未预装/断网的安装边界须实测 [S17][S18]。

### 7.2 依赖审计

保留现有适配的 Rust 库，按实际 Windows target 和启用 features 审核 resolved graph。`Cargo.lock` 中出现 `ring`、`openssl-sys` 等名字，不足以证明 Windows 产品实际链接它们；跨平台/可选依赖要与真实构建区分。反过来，crate API 是 Rust 也不足以证明没有 C/C++/汇编。rustls 的官方 CryptoProvider 文档明确区分 ring、aws-lc-rs 及其他 provider [S5]。

依照本次仅Rust约束，TLS、压缩、解码、图像、数据库、仿真器等非系统实现必须逐项审计；确认存在的非Rust算法依赖要替换，不能作为默认例外。当前Cargo.toml:33使用reqwest的rustls-tls，锁文件解析rustls 0.23.46及ring 0.17.14；这足以将TLS provider列为明确检查项，但本轮没有实际构建来证明Windows最终链接图。rustls提供自定义CryptoProvider及基于RustCrypto/dalek的官方示例 [S5]，可作为Rust实现方向；示例并不证明能直接替换现网TLS需求，仍须核实协议/证书/算法覆盖、安全性质、features和reqwest接入后做互操作测试。未完成前不得声称纯Rust依赖目标已达成；不盲换版本、不把删除重建锁文件当方案。

## 8. 实施顺序与完成条件

以下是后续实施设计，不是本轮已经执行的改动。阶段内可以用旧实现做离线对照，但发布的最终产品不得依赖旧宿主。阶段按验收交付，不凭空给出固定天数或承诺提速比例。

| 阶段 | 具体工作 | 退出门槛 |
|---|---|---|
| P0 基线与约束 | 固定本地功能、页面、目标源、协议/codec、数据与资产清单；补足旧行为 fixture；冻结白名单 | 每项功能有拥有者、对应实现、证据与未完成状态；没有未经同意的例外 |
| P1 核心契约 | Rust 类型/错误/任务模型，网络代理语义、数据迁移和缓存完整性 | 受影响契约与迁移失败回滚通过；已迁模块不新增外部运行时依赖，尚未迁移Spider仅隔离作开发对照，不能发布为最终版 |
| P2 UI 与 bridge | 全页 Dioxus 对照、版本化 PlayerPort、非播放 JS 迁移、窗口/权限生命周期 | 全页状态矩阵与实际 WebView 集成通过；无 React/TS 运行路径 |
| P3 超分与媒体 | Rust policy、抽帧命令、进度/重试、音轨字幕和协议/codec矩阵 | policy Rust向量测试、播放回归和真实GPU验证分别通过 |
| P4 Spider 全量 | 原生 Rust adapter、声明式规则、逐源替换、错误/能力状态修正 | 全部约定目标能力有 Rust 实现，逐源矩阵完成，无 Java/Python/JS Spider 兜底 |
| P5 工程闭环 | Cargo/xtask、资产独立、Rust测试驱动、安装卸载、包内容检查，删除失去用途的旧实现 | 干净环境无 Node/Java/外部播放器可完成构建和目标业务；包内/进程链无禁用运行时 |

P4 应从 P0 起并行推进；它是潜在关键路径，不应留到 UI 完成之后才开始调查。P5 完成前不将过渡构建标记为“完全重构版”。版本、打包或发布仍按用户要求另行确认。

### 8.1 最终验收清单

1. 所有目标业务行为进入可追溯矩阵；不把识别数量、代码行或编译成功当成功能完成率。
2. 全部业务/UI 为 Rust；JS 资产与调用点匹配播放器/WebGL白名单，无通用脚本业务接口。
3. 不启动/分发 JVM、JRE、Java host、dex2jar、unidbg、Node、Python、外部播放器或转码服务。Rust API 包装的非Rust实现必须按依赖边界审计，不能隐藏。
4. 所有目标源与协议有明确 Rust 适配和证据；真实源不可达与未实现分开，不能以源站故障证明兼容，也不能把网络波动全部记为代码错误。
5. 设置/收藏/历史/订阅状态完整迁移，坏文件和失败恢复可测，不覆盖原数据；同URL切集、退出最终进度、AI抽帧恢复不回归。
6. 首屏、滚动、分页、搜索、取消、直播切线、全屏/DPI、快捷键、关闭、重启均真实UI验证；性能在同硬件和固定输入上比较。
7. 网络权限、敏感头、bridge消息、源规则、输入大小与并发边界可验证；UI不渲染不可信执行代码。
8. Rust syntax/check/clippy/受影响测试、干净构建、包内容/哈希/许可、安装卸载检查都有真实结果；不能用旧版PASS代替。

## 9. 本轮验证与限制

- 实测：读取当前 Git 状态/提交和实际源码；使用结构索引辅助定位后读取对应文件；查阅锁定 Dioxus 官方文档与相关官方规范；核对 Java、外部播放器、JS策略、资产和打包依赖。文档UTF-8无BOM、LF、引用编号、Markdown表格、行尾空白与Git差异检查通过；27个最终来源URL均有HTTP 200读取证据，Khronos registry的403已通过引用其官方公开规范源码处理。
- 尚未实测：本轮没有修改产品实现，没有运行 Cargo 编译、业务测试、28项桥接测试、GPU/播放实机测试或真实订阅全量源矩阵；因此不提供新的通过数、提速百分比、兼容率或完成工期。
- 未读取或上传用户私有 data/凭据来生成可用源统计；全量源台账是后续授权实施的第一阶段工作。
- 本轮仅在项目中新增本研究文档，不改版本、不安装、不发布。原有native-rust/target/保持不动；未启动产品进程、服务、监听器或计划任务。
- 清理限制：自动审批策略在命令执行前拒绝删除本轮3份临时子报告，仅返回blocked by policy，未尝试绕过。它们仍位于系统临时目录，文件名为crayon-rust-research-20261204-{core,spider,ui}.md；已汇总的结论均保存在本文档中。

## 10. 主要外部证据

以下资料用于确认架构边界与候选能力，不代表已在本项目验证；项目锁定版本与候选仓库的实际提交优先于“最新”宣传。

- [S1] Dioxus Desktop 0.7.10 官方说明：Rust原生线程运行VirtualDom，经Wry/Tao提供HTML/CSS呈现。https://github.com/DioxusLabs/dioxus/blob/v0.7.10/packages/desktop/README.md
- [S2] Dioxus 0.7.10 Eval 官方文档：结构化双向通信。https://github.com/DioxusLabs/dioxus/blob/v0.7.10/packages/document/docs/eval.md
- [S3] Microsoft WebView2 官方进程模型。https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model
- [S4] Khronos官方WebGL2 timer query规范源码：异步query与GPU disjoint。https://raw.githubusercontent.com/KhronosGroup/WebGL/main/extensions/EXT_disjoint_timer_query_webgl2/extension.xml （registry页面在本轮Shell终检遇到403挑战，改用同组织公开规范源码核验。）
- [S5] rustls CryptoProvider 官方文档：provider与实现边界。https://docs.rs/rustls/latest/rustls/crypto/struct.CryptoProvider.html
- [S6] rjvm 原作者README，固定提交 `201a6b1b4f9aa52ed297332ae7a1822ecc0f253c`。https://github.com/andreabergia/rjvm/blob/201a6b1b4f9aa52ed297332ae7a1822ecc0f253c/README.md
- [S7] Ristretto 原作者README，固定提交 `d544e96e022ecdc764ba3a1b05c953b8d094c6d4`。https://github.com/theseus-rs/ristretto/blob/d544e96e022ecdc764ba3a1b05c953b8d094c6d4/README.md
- [S8] dexparser 原作者README，固定提交 `a5a976b2d965fec40359f28048921c61a454bb0f`。https://github.com/mdeg/dexparser/blob/a5a976b2d965fec40359f28048921c61a454bb0f/README.md
- [S9] unidbg-rs README与Cargo，固定提交 `2a07acdd4e76378c5a071fdbd2fe640458d1daa4`。https://github.com/2noScript/unidbg-rs/blob/2a07acdd4e76378c5a071fdbd2fe640458d1daa4/README.md 与 https://github.com/2noScript/unidbg-rs/blob/2a07acdd4e76378c5a071fdbd2fe640458d1daa4/backend/unicorn2/Cargo.toml
- [S10] 官方规范：JVMS格式/链接/执行、DEX与JNI、Android ABI。https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html 、https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html 、https://source.android.com/docs/core/runtime/dex-format 、https://source.android.com/docs/core/runtime/dalvik-bytecode 、https://docs.oracle.com/en/java/javase/25/docs/specs/jni/functions.html 、https://developer.android.com/ndk/guides/abis
- [S11] FongMi TV Spider接口，固定提交 `e296b5905ddb2ba34914f55c205b8cfb92279bc6`；对应仓库许可须单独核对。https://github.com/FongMi/TV/blob/e296b5905ddb2ba34914f55c205b8cfb92279bc6/catvod/src/main/java/com/github/catvod/crawler/Spider.java 与 https://github.com/FongMi/TV/blob/e296b5905ddb2ba34914f55c205b8cfb92279bc6/LICENSE.md
- [S12] Dioxus 0.7.10框架解释器注入源码，protocol.rs:149–177。https://docs.rs/crate/dioxus-desktop/0.7.10/source/src/protocol.rs
- [S13] Dioxus HTML 0.7.10 MountedData滚动/焦点接口。https://raw.githubusercontent.com/DioxusLabs/dioxus/v0.7.10/packages/html/src/events/mounted.rs
- [S14] Dioxus 0.7.10 Config与默认外链处理源码。https://raw.githubusercontent.com/DioxusLabs/dioxus/v0.7.10/packages/desktop/src/config.rs 与 https://raw.githubusercontent.com/DioxusLabs/dioxus/v0.7.10/packages/desktop/src/webview.rs
- [S15] Dioxus DesktopService与Wry 0.53.5 Windows COM扩展源码。https://raw.githubusercontent.com/DioxusLabs/dioxus/v0.7.10/packages/desktop/src/desktop_context.rs 与 https://raw.githubusercontent.com/tauri-apps/wry/wry-v0.53.5/src/lib.rs
- [S16] Microsoft WebView2安全指南：来源、消息、导航和最小能力。https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/security
- [S17] winresource 0.1.34平台资源编译工具要求。https://docs.rs/crate/winresource/0.1.34/source/README.md
- [S18] Microsoft WebView2 Runtime分发与安装。https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution
