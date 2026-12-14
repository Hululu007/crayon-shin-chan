# Rust 桌面实现

本文对应 **v0.2.0、2026-12-14 的 Rust 工作区**。全量重构仍在进行；本机合同、限定媒体样本、适配器注册覆盖和正式交付分别记录，不能相互替代。使用与迁移见 [根 README](../README.md)，版本变化见 [CHANGELOG](../CHANGELOG.md)。

## 架构与边界

| 层 | 当前职责 | 关键实现 |
|---|---|---|
| Rust 原生核心 | 网络、配置本地解密、订阅、缓存、存储、源协议、媒体代理、账号、AI、进度、弹幕时间轴与超分策略 | `src/` 各服务、`spider/native/`、`media/`、`sr_policy.rs` |
| Rust / Dioxus UI | 首页、分类、搜索、详情、直播、收藏历史、配置源、影视源、账号与设置；弹幕、音轨、字幕、超分控件 | `ui.rs`、`ui/*.rs` 的 `rsx!` 页面 |
| 播放执行 | ArtPlayer / hls.js / mpegts.js / Shaka，播放器桥、帧抽取与 WebGL 绘制 | `ui/player_bridge.js`、`ui/player_capture.js`、`ui/super_resolution.js`、GLSL |

依赖方向为 Dioxus → Rust 应用服务 → 领域与基础设施。播放桥执行 Rust 发出的专用命令，按 session、请求标识、序号及轨道 revision 拒绝过期事件；不接收整个设置对象或通用业务执行权限。弹幕时间轴、超分升降档、抽帧计划和恢复状态归 Rust 所有。

新核心不启动 Java、Node、Python、外部播放器或通用远程解析器，不下载、转换或执行 JAR / DEX。未完成协议明确报错，保留源身份、启停状态、搜索权限及原配置；不会通过删除困难行、缩小分母或外部兜底宣称全量通过。旧 `src/`、`spider-host/` 与 JavaScript 工具仅作历史行为对照。

“Rust 核心 / UI”是业务所有权和进程边界，不表示系统 WebView2、TLS、Windows API 或播放解码器没有其他语言实现。完整 UI 行为、全部源及 ext 变体、硬件和安装交付仍需继续验收。重构开始时的调查与决策见 [REFACTOR_RESEARCH.md](REFACTOR_RESEARCH.md)，其中初始状态不是当前实现清单。

## 运行环境、数据与迁移

Windows x64 需要 Microsoft Edge WebView2 Runtime。普通运行不需要 Rust 工具链、Node.js、JDK 或 Python。当前 portable 的 MSVC 目标使用静态 WebView2 loader；GNU 目标需同级 `WebView2Loader.dll`。程序尚未代码签名。

| 参数或入口 | 行为 |
|---|---|
| 默认 `data/` | 位于实际 exe 同级；保存 JSON 配置、订阅、收藏、历史及相关私有数据 |
| `--data-dir <目录>` | 显式指定数据目录，优先于环境变量 |
| `CRAYON_DATA_DIR` | 无命令行目录时使用 |
| `--version` | 输出 Cargo 版本，不打开 Store 或 UI |
| 「设置 → 关于」 | 查看当前数据目录 |
| `CRAYON_DISABLE_BUNDLED_SOURCES=1` | 隔离验收时关闭首次内置订阅添加与同步 |

配置、收藏和历史兼容旧 JSON 格式，写入采用临时文件与原子替换；坏文件保留并报告错误。旧 `externalPlayer` 等未知兼容字段可保留为数据，但不执行。账号凭据保存在当前数据目录的 `cloud-accounts.json`，AI Key 也属于本机配置；不要把数据目录加入发布包或公开报告。

迁移时退出新旧程序，备份后将旧 `data/` 完整复制到新程序目录，包含需要的本地预设文件；目标已有数据时先处理冲突，不覆盖较新记录。两个版本分别使用各自数据，不并发写同一目录。当前没有与旧 Electron 相同的所有历史路径自动发现与冲突合并能力。

旧 `%LOCALAPPDATA%\Programs\crayon-shin-chan-rust` 目录仍可能由 NSIS 卸载器管理。手工部署当前 portable 时使用独立目录，例如 `%LOCALAPPDATA%\Programs\crayon-shin-chan-native`，备份原快捷方式、保留旧安装与卸载登记用于回退；桌面只保留一个指向新目录的「蜡笔小新」入口。升级该原生目录时保留其现有 `data/`，不以更旧数据覆盖；不要叠加复制旧 JRE / Spider 宿主。旧卸载器不管理新目录；此流程不等于已实现 Rust 原生安装器、卸载、签名或自动更新。

## 功能与模块

| 模块 | 职责 |
|---|---|
| `storage` / `model` / `accounts` | JSON 兼容、原子写入、收藏历史、账号状态与授权数据 |
| `config` / `sources` / `presets` | TVBox、多仓、图片包装及加密配置、手动站点、同步、忽略记录与预设 |
| `http` / `health` / `cache` | 连接复用、超时、取消、请求头、健康记录与有界缓存 |
| `catalogue` / `cms` / `html_rules` / `category` | 首页、聚合搜索、分类、详情及结果归一化 |
| `websites` / `spider` | 原生网站、精确类名与版本对应的 Rust 源适配器 |
| `media` / `media_probe` / `live` | 地址解析、浅探测、受控代理、直播与下载协议 |
| `playback` / `player_contract` / `capture_contract` | 会话、续播、历史、媒体命令与抽帧合同 |
| `danmaku` / `source_danmaku` / `danmaku_timeline` | 在线与本地弹幕、源弹幕、匹配、时间轴及轨道 |
| `ai` / `subtitle` / `sr_policy` | AI 请求、字幕处理与超分策略 |
| `ui` / `webview_policy` | Dioxus 业务界面、原生桌面能力、WebView2 策略与播放执行桥 |

首页按完成顺序逐栏目显示，最终保持配置顺序；分类先显示已就绪站点。缓存与共享请求复用结果，配置 revision 改变后失效；切页、换分类和配置变化取消旧加载，过期结果不能覆盖新页面。这改善首批内容等待，不是所有网络或应用流程的固定提速承诺。

账号页支持保存本人阿里、夸克、UC、百度、光鸭、123 云盘及哔哩哔哩凭据，具体字段按提供方限定。「已设置」仅表示本机存在记录；阿里官方 OAuth 需要用户自己的应用与已登记本机回调。临时推送授权默认监听本机，可显式选择可信局域网 IPv4，成功、取消或 10 分钟到期关闭；它是可写入账号的敏感链接。网盘目录提供导航、显式下载、取消与重试，浏览文件不自动下载。合同与本机桩通过不代表全部公网账号和分享均可用。

AI 资料 / 画面总结只在用户触发时请求配置的服务。抽帧计划、数量 / 字节预算、取消和恢复由 Rust 控制，播放执行层仅采集 video / canvas；不调用外部 FFmpeg 或脚本抽帧。抽取帧不含音轨与原播放 URL，原播放位置及暂停状态需恢复，采样位置不写入观看历史。

## 网络与 WebView2

配置在本地解析和解密，不上传远程解密服务。JSON / JSON5 UTF-8 文本限 8 MiB（含空白），对象与数组合计最多嵌套 64 层，字符串与注释中的括号不计数；图片尾 Base64、2423 密文等原始输入限 32 MiB。本地读取、已知 HTTP 长度与实际收到的解压后数据均限量，未知长度 / 分块响应也逐块检查。

Rust HTTP client 复用连接池，连接超时为 15 秒；具体适配器还有自己的重定向、资源和响应预算。媒体请求的响应准备阶段受总时限约束，持续 body 使用 120 秒空闲读取超时，健康长流不会因固定的请求总时限中断。媒体代理在同一进程的回环地址运行，以不透明媒体 ID / 会话控制目标和生命周期；Range、清单与分片处理按协议限权。站点页面与未知 iframe 受同源限制，媒体重定向按目的域重算授权，站点 Cookie / Authorization 不自动授予外域 CDN。

本机保存的账号 Cookie / token 在出站前按提供方与接口角色校验，只授权官方 HTTPS 默认端口 API；订阅里的自定义 API 地址不能获得本机账号。合同测试使用 Store 实例内显式授予的精确 HTTP 回环 origin，要求 `127.0.0.1` 与非默认显式端口；该许可默认空，不落盘，也不由订阅或环境变量授予。新开 Store 或启动子进程不会继承该许可，测试夹具须显式授权实际处理账号请求的实例。

默认 reqwest client 的代理行为不是旧 Electron“探测系统代理端口失效后仅当前会话直连”的等价实现。Rust HTTP、WebView2 海报 / 媒体和具体代理环境仍需分别验证；程序不会以更改用户全局代理作为替代。

Windows WebView 只允许首次加载确切的内置应用地址，其他顶层导航拒绝；媒体 URL 不因此成为可信文档。首次导航前撤销并回读 profile 历史 ALLOW 权限，权限请求拒绝且不持久化，新窗口与子框架导航由原生回调拒绝。WebView2 `_22` 的 request-source-kinds 过滤覆盖 DOCUMENT 请求，非应用地址用原生空 403 截断；所需接口或注册失败会中止初始化。

CSP 禁止框架、插件、表单提交与 base 改写，同时保留本机 IPC WebSocket、HTTP(S) 媒体、blob 字幕及 HLS worker。锁定 Dioxus 仍需 inline 脚本与 AsyncFunction；受信同源 `about:blank` 脚本可调用父页面 IPC，不能将这套导航策略描述为任意 JavaScript 的安全沙箱。远程内容必须保持为数据。播放页的原始地址仅作文本和复制入口。

## 弹幕

点播页支持 UTF-8 Bilibili XML、弹弹 play 兼容在线搜索 / 选集，以及源播放结果中的结构化自动弹幕。源平台请求和匹配在 Rust 中完成；自动结果可能为空或报错，手动搜索 / XML 可覆盖自动选择，清空会停止当前自动加载。源自动弹幕的本地合同不能代替公网平台或每个 Spider 的桌面验收。

本地 XML 与在线服务响应限 20 MiB、最多 50,000 条；时间轴限制单条文字 4 KiB、总文字 20 MiB，超限拒绝时保留原时间轴。Rust 负责排序、seek、限流、碰撞与轨道，待发最多 256 条、同时显示最多 128 条，支持滚动、顶部、底部模式。源平台请求另受更小的响应与缓存预算约束。

显示、透明度和字号使用 Rust / Dioxus 弹幕面板。`settings.danmaku.enabled` 同时控制手动在线搜索与源自动弹幕加载，不代替 `settings.danmaku.visible` 显示开关；关闭在线开关不影响本地 XML。源自动弹幕使用源元数据及已实现的平台协议，手动服务的 `baseUrl` 留空不会将它改为手动服务请求。切集销毁旧播放会话，旧请求不能回写新集；直播不叠加这条点播弹幕链。当前业务不依赖 ArtPlayer 弹幕插件，薄 JS 仅执行 Rust 时间轴发出的绘制动作。

「设置 → 通用 → 弹幕服务」配置服务根地址，可保留路径前缀或结尾 `/api/v2`。默认地址留空，不绑定公共镜像；服务需要：

- `GET /api/v2/search/anime?keyword=…`
- `GET /api/v2/bangumi/:id`
- `GET /api/v2/comment/:id?format=json`

接口参考 [danmu_api](https://github.com/huangxd-/danmu_api)。作品与剧集请求共用加载锁，离开页面取消请求；初始化期间加载的数据会在播放器就绪后应用。

## 实时超分

设置页保存下次播放默认值；当前播放使用视频下方的 Rust 控件，播放器确认应用后才持久化。音轨与字幕由 Rust 枚举快照驱动选择，命令包含 session、revision 和不透明轨道 ID，拒绝旧快照。旧超分设置兼容，默认 `auto`，非法值归一化。

| 值 | 界面标签 | 执行方式 |
|---|---|---|
| `auto` | 自动（推荐） | 按实测负载逐级升降档 |
| `off` | 关闭，保持原画 | 不绘制超分 |
| `low` | 轻量放大 | 单遍放大与有界锐化 |
| `balanced` | FSR 均衡 | FSR 1 EASU |
| `high` | FSR 高画质 | EASU 后增加 RCAS 自适应锐化 |

手选档位是上限，不强制升档。新上下文从轻量开始，暖机约 2 秒，持续良好余量约 6 秒才升一级；解码掉帧、呈现节奏或 GPU 耗时过预算即降档，退回原画至少冷却 15 秒，再由轻量探测。GPU 单帧预算为 `min(6, 300 / fps)` 毫秒；没有可靠且匹配的异步 GPU 计时时保持轻量，不按显卡型号猜测。帧率使用有界稳定窗口，组合回归覆盖周期掉帧、PTS 抖动和真实帧率改变。策略见 [sr_policy.rs](src/sr_policy.rs)，执行器见 [super_resolution.js](src/ui/super_resolution.js)。

只在实际放大时处理，输出上限 3840×2160、500MP/s。video 保留解码、音频、字幕和时钟，canvas 负责放大；这是空间超分，不含 AI 修复或补帧。暂停、后台、PiP、原生 video 全屏、翻转 / 不支持布局、原生字幕、AI 抽帧、软件渲染、WebGL2 不可用、GPU 故障或检测到 HDR PQ / HLG 时使用原视频。HDR 检测受 WebView2 色彩信息接口限制；GPU 故障不作为媒体错误触发直播换线。

## 媒体诊断与播放联动

按需浅探测最多读取前 4 KiB，限制总时长并可取消；内容特征优先于响应类型和后缀。报告提供识别依据、HTTP 状态、采样量和错误类别，不返回原始地址、请求头或正文；`decodeVerified` 保持 false。探测、签名与协议校验都不能证明实际解码。

ArtPlayer / hls.js 处理普通 MP4 / HLS，mpegts.js 转封装 FLV / MPEG-TS，Shaka 加载 DASH；无本地转码，编码与 MSE 能力由 WebView2 决定，不承诺 DRM。DASH 代理按最终清单地址处理 BaseURL、SegmentTemplate、重定向及 Range；Bili 双轨清单由 Rust 生成、校验与限量暂存。多段 FLV 的顺序、时长、完整性与资源预算由 Rust 校验，桥仅把不透明本机分段交给 mpegts.js，历史使用整部视频时间轴。

内置会话负责续播、周期 / 暂停 / 结束保存；离页、取消与关窗绑定 owner，旧事件不能覆盖新集，直播不写点播历史。`mpv.rs`、`player.rs`、外部播放器设置与启动入口已移除；旧设置字段仅兼容保留。任意配置的远程解析接口退出新核心；具体源自有签名端点由对应 Rust 协议限定，不能扩展为通用兜底。

直播在同一 Rust 进程内接收并代理给播放器。下表仅描述实现子集，合同与传输字节检查不等于真实直播解码：

| 输入 | 已实现子集 | 尚未支持 / 未完成验证 |
|---|---|---|
| `rtmp://` | RTMP v3、AMF0 播放、控制消息、有界 chunk / aggregate，输出 FLV | RTMPS / RTMPE / RTMPT、用户名密码挑战认证 |
| `rtsp://` | RTSP 1.0 DESCRIBE / SETUP / PLAY，TCP interleaved RTP，H.264 / AAC-LC 转 FLV，同源 Basic / Digest、keepalive、RTCP | RTSPS、UDP、H.265、B/SP/SI、SBR / LATM、AU 分片、跨源 control；只接收低延迟 H.264 单 NAL / STAP-A / FU-A 和完整 AAC-hbr AU |
| `udp://` / `rtp://` | 被动 TS188；RTP v2 静态 PT33 MP2T、连续性检查；IP 单播、IPv4 默认接口组播与 `@` 语法 | 组播 / IPv6 尚无实收证据；不支持源过滤、IPv6 组播、RTCP / SRTP、M2TS192 / TS204、丢包修复 |

RTSP 凭据与 RTMP stream key 保留在 Rust，bridge 只收不透明本机地址。登记容器不允许换 token 后缀切换；HEAD 不连接上游或占用 UDP 端口，除初始 `bytes=0-` 外的 Range 明确拒绝。替换、销毁、owner 或代理取消均撤销授权并释放传输资源。

## 下载协议与文件选择

原始入口和 Spider 返回值均在 Rust 中处理。`thunder://` 只解包严格 `AA<HTTP(S)>ZZ` Base64，保留内部查询字节，不递归解释下载协议。BitTorrent v1 磁链与 HTTP(S) `.torrent` 使用同进程 Rust 引擎，元数据、文件数、分片、并发读取和私有缓存均有上限；多文件媒体必须由用户显式选择，不自动挑最大文件。

eD2k 使用 Rust TCP、hashset 和 range 传输，完整分片先通过 MD4 再提供字节。链接可带显式 sources；否则使用设置中最多 4 个 IPv4:端口寻源，留空不自动加公共节点。单文件及全局缓存预算均不超过 8 GiB，大文件需协商能力；寻源按长度编码 size32 或 `0 + size64`，受限支持 C5/A3 64 位请求与同范围 E3/46、C5/A2 混合响应。

eD2k 尚不支持 Kad、Low-ID 回调、IPv6、压缩、混淆及其他 eMule 扩展。跨 4 GiB 合同使用单分片内存数据，不证明公网 eMule / aMule 互通或出画。`tvbox://` 传输仍未实现。

下载内容以绑定文件、session 和 owner 的不透明本机地址提供，支持 HEAD / 单段 Range，首个块先通过协议校验，不向 bridge 暴露 peer、磁盘路径或外部下载器。取消、TTL 与关闭撤销授权，每次 HTTP body 交付前复查。并发清理等待同一上下文关闭，失败保留上下文与预算以便重试；永久取消返回 `ConnectionAborted`。下载成功仍保留 `decodeVerified=false`。

## 网站源与 Spider

调度表 [native.rs](src/spider/native.rs) 注册 **43 个精确类**，区分大小写；`Jianpian` 与 `JianPian` 是独立协议。注册、`runtime_status.ready` 或 `native_manifest` 仅说明 Rust 入口 / 声明存在，`liveVerified` 保持 false，不能作为全部能力、公网可用性或解码结果。

2026-12-05 只读安装缓存盘点保留 2 个订阅的 46 个原始站点行，归一化后仍 46 行；40 个 Spider 行、28 个精确类均命中入口，未注册 Spider 行为 0，兔小贝精确别名已迁入网站适配器，归一化不支持行为 0。此快照未联网、同步或改写用户数据，不覆盖未订阅配置和后续上游变更；40/40 与 28/28 不能解释为协议完成或真实播放通过。固定 15 类研究样本也不是用户全量分母。

当前主要实现与限制：

| 范围 | 当前行为与边界 |
|---|---|
| AppGet / AppDrama2 / AppRJ / AppQi | 对应精确缓存版本的协议与 ext；同名异版不能混用。AppRJ 按源返回的 `parse_urls` 顺序请求解析器，支持跨源地址且不转发源凭据、不跟随跨源重定向；AppGet / AppQi 部分外部解析仍未迁移 |
| Gulu | 原生握手、协议与显式 server 解析；`server=false` 不透明模板依赖的本地算法尚缺，明确报错，不请求通用模板解析服务 |
| Czsapp / Ddys | Rust AES-CBC、gzip、WebVTT 字幕处理；字幕失败独立报告，不丢弃有效视频，取消向上传播。Czsapp iframe 页面只接收源站同源两种已知协议 |
| Bdys | 需显式 `ext` 根地址或 `native.baseUrl`；3354 字节前缀 + gzip 封装 HLS 在 Rust 解包，清单限 1 MiB，只支持完整明文 VOD TS，不支持封装内加密 / 变体 / 未登记指令 |
| Kuaikan | 签名登录、配置会话、RSA ticket、AES-CBC；搜索只支持第一页，按源签名端点依次尝试，失败仅接收已识别 HTTP 媒体直链 |
| Jianpian / JianPian | 各自实例登记的 P2S HTTP 镜像和带分片校验的 TCP P2P 流式读取；公网 P2P 未验收，UDP、NAT 穿透、压缩节点表、长会话保活未实现；`JianPian` 官方站 `parse=1/jx=1` 未迁移 |
| Dm84 / HHJX | 同源 `/api.php`；固定 iframe 输入本地读取，不请求解析网页、`/api/parse` 或 `/getts`。已知直链 / 官方优酷 VID 走 Rust 专用协议；未知网页、加密、不透明输入未迁移，公网优酷样本曾返回业务错误 `-6004` |
| Ikanbot | 四域间受限 HTTPS 重定向仅授予精确 Ikanbot 类，其他源没有同域别名权限 |
| 兔小贝 | 原生官网分类 / 列表 / 详情与媒体签名检查通过限定公网合同，未执行旧 JS 规则，未验证解码 |

网站推荐订阅可在设置中手动添加，或导入 [website-sources.json](../samples/website-sources.json)，首次启动不自动添加看看鸭 / Animoe。网站适配器复用 Rust 目录、媒体、连接池、缓存与取消预算。Animoe 受验证页影响，非标准 `enc` 清单不支持。

站点 / 播放页面限同源，未知外域分集不进入通用嗅探；Animoe 媒体重定向要求同源。未知网页的 HTTP、meta、location、提取地址只允许初始同源页或路径已识别媒体，查询中的 `.mp4` / `.m3u8` 不算媒体后缀。SaoHuo 未知外域 iframe 请求前拒绝。明确 `parse=0` 媒体、正常分片代理与独立诊断保留无后缀 CDN 语义，这不是通用网络沙箱。

旧缓存只用于只读盘点与用户确认后的清理；清理仅识别归档文件名并拒绝越界 / reparse point，不下载或恢复旧运行时。历史 dex2jar、JVM、mpv 测试只对应旧架构。

## 构建与验证

需要 Rust 与 Windows 原生工具链：MSVC 用 Visual Studio C++ Build Tools / Windows SDK，GNU 用 MinGW-w64（含 windres）。编译、资产校验及 Rust 合同不依赖 Node / pnpm / JDK / Python / `node_modules`。以下在 `native-rust/` 执行：

```powershell
cargo xtask assets verify
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets --no-default-features -- -D warnings
cargo test --locked --workspace --all-targets
cargo test --locked --workspace --all-targets --no-default-features
cargo xtask build
cargo xtask run --data-dir target/dev-data
```

`cargo xtask check` 组合资产、fmt 和默认 desktop 的全 targets 严格 Clippy；`--no-default-features` 选择核心配置，需要分别执行两次才覆盖两配置。`cargo xtask test` 运行关闭 desktop 的应用全部 targets，排除正在运行的 xtask 本身；Windows 锁定 exe，工具测试单独用 `cargo test --locked -p xtask`。这些快捷命令不能替代上面两配置 workspace 全 targets 门禁。

`xtask build` / `run` 支持 `--release` 和 `--target <triple>`，读取 Cargo 返回的真实 exe 位置，遵守 `CARGO_TARGET_DIR` 与目标配置。GNU 从锁定依赖复制同架构 loader 并校验摘要；构建失败不启动，程序非零退出返回失败。`TVBox.cmd` / `TVBox-dev.cmd` 直接调用 Cargo，`TVBox-built.cmd` 仅运行已有 debug exe，缺失时报错。根 `package.json` 只保留 Cargo 兼容入口。共用输出目录时，无桌面构建可能覆盖同名 exe，UI 验收前最后构建 desktop。页面文件不足可对单次命令加 `--jobs 1`，不改变测试范围。

`assets/manifest.json` 固定 ArtPlayer 5.4.0、hls.js 1.7.3、mpegts.js 1.8.2、Shaka 5.3.6、样式、图标、预设与许可的来源 / 版本 / 字节数 / SHA256。项目自有 `styles/pages.css` 从来源版本迁移时仅移除末尾一个空行；清单记录当前文件的实际摘要。资产禁用 Git 换行转换，校验拒绝缺失、篡改、未登记文件、越界与许可缺失；编译不联网下载或重新生成脚本。`vendor/dioxus-desktop/` 的 0.7.10 最小 Rust 补丁提供 WebView builder / 原生初始化 hook，直接使用发布包现有 JS，不调用 Bun，详见 [CRAYON-PATCHES.md](vendor/dioxus-desktop/CRAYON-PATCHES.md)。

### 源盘点与公网矩阵

只读盘点不创建 Store、不联网、不输出订阅 URL / 头 / ext 原文，保留禁用行和重复行，区分归一化丢弃、不支持与未注册行；ext 以归一化 JSON SHA256 区分，JAR 引用变体不是内容哈希数。以下将 `config-snapshot.json` 替换为实际的本地 `sources.json` 或含 `sites` 的配置快照路径：

```powershell
cargo test --locked --no-default-features --example source_inventory
cargo run --locked --no-default-features --example source_inventory -- .\config-snapshot.json
```

以下从仓库根目录运行固定 15 行公网矩阵。保留顺序、重复项、禁用标记与精确类名，不减少失败分母；每例用独立临时 Store，不读取已安装账号。命令会访问用例中的公开源，并将报告写到被 Git 忽略的 `spider-reports/`：

```powershell
$matrixOutput = Join-Path spider-reports ("rust-native-" + (Get-Date -Format yyyyMMdd-HHmmss))
cargo test --locked --manifest-path native-rust/Cargo.toml --no-default-features --example spider_live_matrix
cargo run --locked --manifest-path native-rust/Cargo.toml --no-default-features --example spider_live_matrix -- --cases spider-tests/cases.json --out $matrixOutput
```

报告逐行记录失败阶段、超时、跳过原因和 `decodeVerified=false`；`player` 返回 URL 仅验证解析，不能证明 WebView2 解码。定时工作流上传报告为 Actions artifact，本 README 不链接未提交的本机报告。

### 真实 WebView2 夹具

以下从 `native-rust/` 运行。夹具创建本机 HTTP 服务、独立 TEMP 数据与真实窗口，结束检查进程 / 服务与数据回收；它会下载固定公开媒体样本，不能作为纯离线单元测试：

```powershell
cargo xtask build
cargo run --locked --example desktop_fixture -- --self-check
cargo run --locked --example desktop_fixture -- --playback-check
cargo run --locked --example desktop_fixture
cargo run --locked --example webview_security_fixture
```

`--self-check` 验证 Rust 本机服务，`--playback-check` 在真实 WebView2 中自动验证双段 FLV 六阶段、超分回执、DASH 轨道 revision 及旧命令拒绝；无参数打开隔离 UI 供实际操作。`CRAYON_SMOKE_MEDIA` 可指定 HTTP(S) 测试媒体，但不替换 FLV 等夹具各自固定资源。安全夹具验证当前生产导航 / 新窗口 / frame / IPC 策略，也明确保留同源脚本可访问父 IPC 的阳性对照。

## 便携交付与发布

下面命令只组装 / 验证 portable，不安装、不发布；执行打包仍需明确授权。在 `native-rust/` 中，输出须为 `target/` 内新目录或空目录，拒绝越界、symlink / junction、覆盖已有内容及用户 `data/`：

```powershell
cargo xtask build --release --target x86_64-pc-windows-msvc
cargo xtask package --exe target/x86_64-pc-windows-msvc/release/crayon-rust.exe --target x86_64-pc-windows-msvc --output target/portable
cargo xtask verify --directory target/portable
```

GNU package 还需 `--loader <路径>`，必须与锁定 `webview2-com-sys` 相同。工具用离线锁定 Cargo metadata 读取版本和许可，复制 exe、必要 loader、图标、许可与校验清单，播放资产内嵌。普通 portable 的 PE 检查只验证 x64 EXE / DLL 形态；需要产品版本、ZIP 与发布说明合同使用：

```powershell
cargo xtask release check
cargo xtask release package --exe target/x86_64-pc-windows-msvc/release/crayon-rust.exe --target x86_64-pc-windows-msvc --output target/release-assets
cargo xtask release verify --directory target/release-assets
```

release 命令对照 Cargo、兼容清单、资产、显式 / 标签版本，验证 PE `RT_VERSION` 各语言文件 / 产品版本，生成并复验 Stored ZIP、SHA256 和说明。ZIP 拒绝穿越、重复、大小写替换、加密、特殊文件、前缀与尾随数据；SHA256 是完整性检查，不代替签名。

缺少许可证正文的 crates.io 发布包通过 [固定许可补充清单](licenses/rust-supplements/README.md) 补齐：55 个精确依赖版本绑定包 SHA256、可用的 Git 提交、声明与来源，19 个正文文件按摘要校验。保留上游正文与 Cargo 原始作者；上游也缺正文时使用独立固定提交的 SPDX 标准文本。未知项、身份变化或正文损坏仍拒绝打包，运行打包工具不联网补下载。

主 CI 全部质量门禁与桌面构建使用 Cargo。推送 `v*` 标签或手动触发会生成并验证 Windows x64 便携 ZIP、SHA256 与发布说明，作为 Actions artifact 上传；该 workflow 不创建 GitHub Release，正式 Release 需单独发布已校验资产。当前最新正式发布为 [v0.2.0（2026-12-14）](https://github.com/byqianye/crayon-shin-chan/releases/tag/v0.2.0)，Windows x64 ZIP SHA256 为 `43d85db92c4e0308e3d6c7310b5aaa9b0866060a6463ebbbfc9c3bbe8248a514`。当前没有 Rust 原生安装器、卸载器、签名或自动更新；v0.1.13 历史包仍含旧 Spider 运行时。

## 本机验证记录

### v0.2.0（2026-12-14）

本轮实际执行的结果如下：

| 检查 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 通过 |
| desktop / core 两配置严格 Clippy（`-D warnings`） | 通过 |
| desktop workspace 全 targets 测试 | 通过，0 失败 |
| `--no-default-features` workspace 全 targets 测试 | 通过，0 失败 |
| 内嵌资产 | 26 项，SHA256、版本、许可均通过 |
| `cargo xtask release check` | 通过，源码版本 `0.2.0` |
| MSVC Release 构建 | 通过，Windows x64 `crayon-rust.exe` |
| `cargo xtask release package` | 通过，生成 portable ZIP、SHA256 和说明 |
| `cargo xtask release verify` | 通过，ZIP 内容、PE 版本资源和清单复验通过 |

本地生成的 ZIP 为 `CrayonShinChan-0.2.0-rust-x64.zip`，大小 39,751,245 字节，SHA256 为
`43d85db92c4e0308e3d6c7310b5aaa9b0866060a6463ebbbfc9c3bbe8248a514`。桌面 workspace 串行测试为 471 项通过、0 失败、3 项既有忽略；core workspace 为 378 项通过、0 失败、1 项既有忽略。core 测试使用唯一回调端口避免并行夹具冲突；本机测试关闭调试符号以避免 MSVC PDB 链接器资源错误。该记录不代表所有公网源、WebView2 编解码、硬件、账号或安装升级矩阵均已验收。

### v0.1.16（2026-12-13）

本轮实际执行的结果如下：

| 检查 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 通过 |
| desktop / core 两配置严格 Clippy（`-D warnings`） | 通过 |
| desktop workspace 全 targets 测试 | 通过，0 失败 |
| `--no-default-features` workspace 全 targets 测试 | 通过，0 失败 |
| 内嵌资产 | 26 项，SHA256、版本、许可均通过 |
| `cargo xtask release check` | 通过，源码版本 `0.1.16` |
| MSVC Release 构建 | 通过，Windows x64 `crayon-rust.exe` |
| `cargo xtask release package` | 通过，生成 portable ZIP、SHA256 和说明 |
| `cargo xtask release verify` | 通过，ZIP 内容、PE 版本资源和清单复验通过 |

本地生成的 ZIP 为 `CrayonShinChan-0.1.16-rust-x64.zip`，大小 39,928,402 字节，SHA256 为
`63ab9f7e5509ec135d480e34dbafe912e8831650c6b114cc508c0fd3e0680e10`，与 [GitHub v0.1.16 正式发布资产](https://github.com/byqianye/crayon-shin-chan/releases/tag/v0.1.16) 一致。两套 workspace 测试采用单任务串行执行，以避免 Windows 并行链接时的页面文件峰值；串行结果均为 0 失败。该记录覆盖源码合同和发布包完整性，不代表所有公网源、WebView2 编解码、硬件、账号或安装升级矩阵均已验收。

### v0.1.14（2026-12-06）

### 本次缺陷修复门禁（v0.1.14）

| 门禁 | 通过 | 失败 | 显式忽略 |
|---|---:|---:|---:|
| desktop workspace 全 targets（75 套） | 1,271 | 0 | 5 |
| `--no-default-features` workspace 全 targets（74 套） | 1,169 | 0 | 5 |

两套各 5 项 ignored 均为既有公网诊断，没有新增忽略项。6 项搜索 UI 回归、6 项网盘目录 / 下载 UI 回归及 50 项 xtask 测试均已通过，包含在对应全量门禁内，不另行累加。真实 HTTP 代理长流持续约 125 秒、接收 1,150 块后仍保持连接；这验证了健康传输可跨过旧的 120 秒总时限，不代表所有公网媒体长期稳定。

最终源码的两配置 fmt / 全 targets 严格 Clippy（`-D warnings`）、26 个内嵌资产与发布版本一致性校验均通过。真实 WebView2 播放回归再次通过首播、跨 33.042 秒 FLV 段边界、回跳、暂停、销毁重挂与历史续播，以及超分 off / auto 回执、DASH 音轨 revision 和旧命令拒绝；该轮子进程、Rust 测试服务器与独立 TEMP 数据已回收。

### 本次安装与分发验证（v0.1.14）

MSVC Release 构建、release package 与 release verify 均退出 0 并报告 `[PASS]`，生成 Windows x64 便携 ZIP、SHA256 清单和发布说明。893 个分发文件复制到 `%LOCALAPPDATA%\Programs\crayon-shin-chan-native` 后逐项长度 / SHA256 一致，安装目录现有 `data/` 的 1,597 个文件与安装前最新备份逐项一致，没有用旧数据覆盖；保留两代安装回滚备份及原快捷方式副本。

安装 exe SHA256 为 `61f804812ac053ff7072ec8e301e5a65e66c3ff9bc1e5303b0ced6f6dd442e74`，CLI、产品与文件版本均为 `0.1.14`。实际启动后首页显示 v0.1.14、2 个配置源、46 个站点及观看历史，正常关窗后应用与所属 WebView2 进程均退出。用户与公共桌面复核仅一个「蜡笔小新」快捷方式，目标为本次安装的 exe，参数为空。此记录验证该机的 portable 升级与启动，不代表全部账号、源、硬件或完整升级矩阵。

Windows GUI 子系统程序的 CLI 验收需重定向输出并显式等待进程退出后读取退出码；不直接依赖 PowerShell 调用 GUI exe 后的 `$LASTEXITCODE`。本轮安装校验按此方式实际读回版本。

### 发布后 Rust 1.100 构建兼容修复（2026-12-07）

v0.1.14 发布后，云端 Rust / Clippy 1.100 的 `chunks_exact_to_as_chunks` 新检查使原发布提交的 CI 与标签 artifacts 工作流失败；本机 Rust 1.90 未包含该 lint。`main` 对 PE 版本资源的 UTF-16 解码改用等价的 `as_chunks::<2>()` 定长数组 API，保留原有偶数字节与边界检查，没有增加 lint 豁免或跳过门禁。

首个工具调整已在本机 Rust 1.90 通过 workspace fmt、xtask 全 targets 严格 Clippy、50 项 xtask 测试及现有 v0.1.14 分发包的 release verify。随后云端应用目标继续报告相同分组 lint，以及 Hxq 的 `unnecessary_sort_by`；三个子代理分模块复核并等价替换其余固定分组与测试夹具，排序改为稳定的 `sort_by_key(Reverse(updated))`，保留相同时间项的原顺序。

完整兼容补丁已在本机 Rust 1.90 再次通过两配置 fmt / 全 targets 严格 Clippy，core 74 套测试 1,169 项通过、desktop 75 套测试 1,271 项通过，均为 0 失败、5 项既有公网诊断忽略；26 项资产检查与现有 v0.1.14 的 release verify 再次报告 `[PASS]`。没有新增忽略项，也未修改依赖或工作流以规避检查。

后续云端检查还要求 Quark / UC 合同断言以 `rfind` 替代 `filter(...).next_back()`；该调整保持查找最后一条播放请求的语义。workspace fmt、该测试目标在 desktop / core 两配置的严格 Clippy 与各 12 项合同测试均通过，0 失败、0 忽略。

Rust 1.100 还识别出超分快照独立性测试中被修改却未读取的副本；补充副本值断言，继续验证原策略不受影响。workspace fmt、该目标两配置严格 Clippy 与各 15 项测试均通过，0 失败、0 忽略，没有删除断言或增加 warning 豁免。

已发布的 v0.1.14 标签、分发资产与本机安装保持不变；`main` 的兼容补丁只调整等价的数组分组和排序表达式，不增加功能或改变协议。后续 CI 与手动 artifacts 工作流验证包含完整兼容补丁的 `main`；此记录不预先声明云端成功，也不把手动 artifacts 当作覆盖已发布 Release 的操作。

### 重构阶段门禁（本次修复前）

以下是此前已执行并观察到的本机记录，不替代上方本次缺陷修复后的结果，也不等于对应 GitHub Actions 或正式 Release 已通过。

| 门禁 | 通过 | 失败 | 显式忽略 |
|---|---:|---:|---:|
| desktop workspace 全 targets（73 套） | 1,237 | 0 | 5 |
| `--no-default-features` workspace 全 targets（72 套） | 1,141 | 0 | 5 |

fmt 与两配置全 targets 严格 Clippy（`-D warnings`）通过；两套各 5 项 ignored 均为既有公网诊断，未通过增加忽略项换取通过。26 个内嵌资产的文件、摘要、版本和许可校验通过，最后重建 desktop debug 主入口。打包 / 发布工具的合成合同不能当作真实安装包验收。

### 重构阶段安装与分发工具验证（v0.1.13）

上述完整门禁之后，新增 7 项许可补充回归，`cargo test --locked --package xtask` 共 50 项通过、0 失败、0 忽略；workspace fmt 和 xtask 全 targets 严格 Clippy 通过。修正项目 CSS 末尾空行后，26 项资产重验通过，最终 MSVC Release 构建退出 0；vendored Dioxus 在 Release 配置仍有 2 条未使用代码告警。

Rust 工具实际组装并复验 893 个分发文件，复制到 `%LOCALAPPDATA%\Programs\crayon-shin-chan-native` 后再次复验，随后才加入用户数据。旧 `data/` 的 1,481 个文件、166,410,251 字节逐项 SHA256 相同；旧安装与原快捷方式保留，新建独立「蜡笔小新（Rust 原生）」桌面与开始菜单入口，快捷方式目标读回一致。安装 exe SHA256 为 `6bdbf263941e7aa62c1aef94ead8bd8f210d0b8375d5beddbfa1b8b2c4c7d276`，CLI、产品与文件版本均为 `0.1.13`。

从安装目录实际启动，WebView2 首页显示 2 个配置源、46 个站点、历史记录及 v0.1.13；验收窗口随后正常关闭。此流程验证手工并行部署、数据复制和启动，不等于已有 Rust 安装向导或全部源、全部账号、完整数据升级验收。

### 严格 Rust 桌面样本

Rust `desktop_fixture` 的隔离服务与 Dioxus / WebView2 窗口未启动 Node、Python、Java、外部播放器或外部解析器。HLS 连续出画；Czsapp 字幕经 Rust AES / gzip / VTT 后实际显示。暂停于 02:21 抽 32 帧送本机 Rust AI 桩后恢复原位置与暂停，历史读回 position=141、duration=634，未写入采样位置。分类、搜索、详情、收藏历史、影视源与设置经过限定操作，不代表所有 UI 状态。

Bili 双轨 DASH 的视频时钟持续推进并播放结束，Rust 服务器观察到音视频两轨请求；手动弹幕加载 360 条并显示滚动 / 顶部 / 底部。未验证扬声器声响，手动弹幕不等于源自动弹幕全量验收。

双段 H.264 / AAC FLV 每段 33.042 秒，总长 66.084 秒，真实 WebView2 重跑退出 0、夹具 `[PASS]`：首播、边界前 seek、自然跨段、回跳第一段、暂停、销毁重挂历史续播六阶段通过；重挂由运行时恢复历史，验收代码没有发送 seek。自然跨段时钟从 31.952160 秒到 34.402593 秒，总帧由 64 到 125；暂停时钟与帧保持不变。

同次验证超分 `off/auto` 应用回执与持久化、DASH 音轨 revision 2→3、拒绝旧 revision，音视频请求及视频帧推进。夹具记录 DASH video / audio 各 4 次，FLV 解析及两段请求各 2 次；该轮子进程树、Rust 服务器与隔离数据已回收。此样本没有人耳音频、主观画质、完整 UI、全部源或硬件矩阵证据。

### 固定公网诊断

用例文件 [cases.json](../spider-tests/cases.json) SHA256 为 `4bb510fa51f4c4485920720f9cd4a96258ab0255669e3adb303d94fdd53f1942`。最近执行保留 15 行与顺序，`caseCount` / `recordedCaseCount` / `completedCaseCount` 均为 15，`executionComplete=true`：

| 阶段结果 | 行数 |
|---|---:|
| `search_error` | 10 |
| `empty_search` | 2 |
| `timeout` | 1 |
| `url_resolved` | 1 |
| `parse_required` | 1 |

MeijuTT 首页返回 7 类，分类与搜索在连接阶段约 15 秒超时，未执行详情 / 播放，单阶段配置超时为 20 秒；Ikanbot 仅得到播放地址，SP360 仍需 `parse=1/jx=1` 分支。顶层及全部行 `decodeVerified=false`。无 harness / 清理错误不等于公网源出画；搜索错或空结果也不能据此断言源永久失效。

## 尚未完成

- Gulu 不透明模板、外部通用解析、未知 iframe / HHJX、`tvbox://` 以及上表各协议缺口。
- 全部原站点与 ext 变体的逐能力矩阵、公网账号 / 分享、源自动弹幕与完整播放链验证。注册数、固定 15 类样本和浅探测均不能替代。
- 完整 UI 的空 / 错 / 取消 / 重启 / 焦点 / 可访问性交互，全部硬件、编码、长时间播放、多显示器 / DPI、扬声器及主观画质。
- Rust 与 WebView2 在实际代理环境中的一致性、历史数据自动发现与冲突处理。
- 原生安装、卸载、签名、自动更新和完整升级 / 回退矩阵。手工 portable 部署只证明相应本地操作。

## 历史证据

以下只保留有用的边界，不能计入当前全部能力通过数。旧版 Node / Electron / JVM / mpv 测试与安装链见 [CHANGELOG](../CHANGELOG.md) 和历史源码，不再作为当前运行 / 发布操作指引。

2026-11-29 的 v0.1.11 超分样本在 RTX 5070 Laptop / ANGLE D3D11 上，将连续合成 WebM 从 1280×720 放大到 1920×1080。约 40 秒观察中自动档经历原画保护、轻量、均衡、高画质；191 个有效异步 GPU 查询的混合中位数 0.750ms、P95 2.588ms，末值 1,219 帧、掉帧 1。它只证明该机合成视频的流程，不能解释为各固定档基准、真实影视画质或全硬件结果；后续另一次 40 秒回归只稳定在均衡档。

历史 WebView2 的五档、暂停恢复、真实 GPU 上下文丢失回退与资源回收通过。v0.1.12 全屏样本覆盖按钮、Esc、双击、网页全屏、销毁退出及最大化恢复；真全屏隐藏标题栏 / 边框 / 任务栏，未覆盖多显示器与全部 DPI。根 README 截图保留这些历史版本标签与 Sintel 署名。

2026-11-28 网站样本中，看看鸭有一条 HLS 通过内容签名但未验证出画，“庆余年”部分线路返回 403 / 404；Animoe 被 Cloudflare 拦截。它们是当日观察，不承诺现在可用。旧安装、缓存恢复、外部播放器 IPC 与 Electron 对照回归均不能替代本轮 Rust 安装 / 解码验收。

## 许可

项目使用 [MIT](../LICENSE)。固定资产与来源见 [manifest.json](assets/manifest.json)，便携工具收录第三方许可与声明。EASU / RCAS 取自 [SharpView 固定提交](https://github.com/skateddu/sharpview-fsr-video-upscaler/tree/e5e7b56755d123c076ce1c6eb0605721f0027c48/src/core/shaders)，源自 [AMD FidelityFX FSR 1](https://github.com/GPUOpen-Effects/FidelityFX-FSR)。本地 [easu.frag.glsl](src/ui/shaders/easu.frag.glsl) 与 [rcas.frag.glsl](src/ui/shaders/rcas.frag.glsl) 保留 [SharpView MIT](../licenses/SharpView.txt)（Copyright 2026 Andrea Cadeddu）和 [AMD MIT](../licenses/FidelityFX-FSR.txt)（Copyright 2021 Advanced Micro Devices）。旧包的 JRE 许可仅属于历史运行时，不是新 Rust portable 的组成要求。
