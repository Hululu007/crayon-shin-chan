use super::*;
use crate::{
    catalogue::Catalogue,
    danmaku::DanmakuService,
    danmaku_timeline::{DanmakuOptions, FrameInput, Timeline},
    live::Live,
    media::{Media, MediaProxy},
    model::merge,
    playback::Playback,
    player_contract::{
        BridgeGate, Command, EventKind, Recovery, TrackKind, TrackSnapshot, VERSION,
    },
    source_danmaku::SourceDanmaku,
    sources::Sources,
    sr_policy::{Decision, Mode, Policy},
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::Mutex,
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::time::{Duration, timeout};

#[derive(Clone, Default)]
pub(super) struct PlaybackControls {
    pub session: String,
    pub tracks: TrackSnapshot,
    pub super_resolution: Option<Decision>,
}
impl PlaybackControls {
    fn begin(session: &str, mode: Mode) -> Self {
        Self {
            session: session.into(),
            tracks: TrackSnapshot::default(),
            super_resolution: Some(Policy::new(mode).snapshot()),
        }
    }
    pub fn accept_tracks(&mut self, session: &str, tracks: TrackSnapshot) {
        if self.session == session && tracks.revision >= self.tracks.revision {
            self.tracks = tracks;
        }
    }
    pub fn confirm_sr(&mut self, session: &str, plan: Decision) {
        if self.session == session {
            self.super_resolution = Some(plan);
        }
    }
    fn retire(&mut self, session: &str) {
        if self.session == session {
            *self = Self::default();
        }
    }
}

pub(super) struct Services {
    pub store: Arc<Store>,
    pub sources: Arc<Sources>,
    pub catalogue: Arc<Catalogue>,
    pub danmaku: DanmakuService,
    pub source_danmaku: SourceDanmaku,
    pub media: Arc<Media>,
    pub live: Arc<Live>,
    pub shutdown: tokio_util::sync::CancellationToken,
    proxy: tokio::sync::OnceCell<MediaProxy>,
    playback: Playback,
    bridge: Mutex<BridgeGate>,
    timeline: Mutex<Option<Timeline>>,
}
impl Services {
    pub fn new(store: Arc<Store>) -> Result<Self> {
        let sources = Arc::new(Sources::new(store.clone())?);
        let catalogue = Arc::new(Catalogue::new(sources.clone()));
        let media = Arc::new(Media::new(catalogue.clone())?);
        let live = Arc::new(Live::new(media.clone()));
        let playback = Playback::new(store.clone());
        Ok(Self {
            store,
            catalogue,
            danmaku: DanmakuService::new(sources.clone()),
            source_danmaku: SourceDanmaku::new()?,
            sources,
            media,
            live,
            shutdown: tokio_util::sync::CancellationToken::new(),
            proxy: tokio::sync::OnceCell::new(),
            playback,
            bridge: Mutex::new(BridgeGate::default()),
            timeline: Mutex::new(None),
        })
    }
    pub fn replace_danmaku(&self, session: &str, items: &[Value]) -> Result<()> {
        self.timeline
            .lock()
            .map_err(|_| anyhow::anyhow!("弹幕状态锁异常"))?
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("播放器尚未就绪"))?
            .replace(session, items)
    }
    pub fn set_danmaku_options(&self, session: &str, options: &DanmakuOptions) -> Result<()> {
        self.timeline
            .lock()
            .map_err(|_| anyhow::anyhow!("弹幕状态锁异常"))?
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("播放器尚未就绪"))?
            .set_options(session, options)
    }
    pub fn active_session(&self) -> Option<String> {
        match self.bridge.lock() {
            Ok(gate) => gate.active_session(),
            Err(error) => {
                eprintln!("[player] 读取活动播放会话失败：{error}");
                None
            }
        }
    }
    fn render_is_current(&self, session: &str) -> bool {
        !self.shutdown.is_cancelled() && self.active_session().as_deref() == Some(session)
    }
    pub async fn prepare_quality_switch(&self, session: &str) -> Result<bool> {
        if session.is_empty() {
            return Ok(true);
        }
        let snapshot = self.command(session, Command::Snapshot).await?;
        if snapshot["capturing"] == true {
            anyhow::bail!("AI 抽帧期间不能切换清晰度");
        }
        let paused = snapshot["paused"]
            .as_bool()
            .ok_or_else(|| anyhow::anyhow!("播放器没有返回暂停状态"))?;
        let mut checkpoint = self.command(session, Command::Pause).await?;
        if checkpoint["capturing"] == true {
            anyhow::bail!("AI 抽帧期间不能切换清晰度");
        }
        checkpoint["session"] = json!(session);
        checkpoint["event"] = json!("pause");
        self.playback.event(&checkpoint, now())?;
        Ok(!paused)
    }
    fn begin_player(&self, session: &str, mode: Mode) -> Result<()> {
        let mut gate = self
            .bridge
            .lock()
            .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?;
        let mut timeline = self
            .timeline
            .lock()
            .map_err(|_| anyhow::anyhow!("弹幕状态锁异常"))?;
        gate.begin(session, mode)?;
        let mut next = Timeline::new(session);
        next.set_options(
            session,
            &DanmakuOptions::from_settings(&self.store.settings()?["danmaku"]),
        )?;
        *timeline = Some(next);
        Ok(())
    }
    fn render_plan(
        &self,
        event: &crate::player_contract::EventEnvelope,
    ) -> Result<Option<Command>> {
        if !self.render_is_current(&event.session) {
            return Ok(None);
        }
        if matches!(event.kind, EventKind::SrSample { .. } | EventKind::SrReset)
            && self
                .bridge
                .lock()
                .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?
                .mode_pending()
        {
            return Ok(None);
        }
        Ok(match &event.kind {
            EventKind::SrSample { sample } => {
                let context = [
                    sample.source_width,
                    sample.source_height,
                    sample.output_width,
                    sample.output_height,
                ]
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .and_then(|v| <[f64; 4]>::try_from(v).ok());
                let plan = self
                    .bridge
                    .lock()
                    .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?
                    .sample(sample);
                Some(Command::SrPlan { plan, context })
            }
            EventKind::SrReset => {
                let plan = self
                    .bridge
                    .lock()
                    .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?
                    .reset_policy();
                Some(Command::SrPlan {
                    plan,
                    context: None,
                })
            }
            EventKind::Surface {
                width,
                height,
                rate,
                playing,
                seek,
            } => self
                .timeline
                .lock()
                .map_err(|_| anyhow::anyhow!("弹幕状态锁异常"))?
                .as_mut()
                .and_then(|timeline| {
                    timeline.frame(
                        &event.session,
                        FrameInput {
                            position: event.position,
                            playing: *playing && !event.capturing,
                            rate: *rate,
                            width: *width,
                            height: *height,
                            seek: *seek,
                        },
                    )
                })
                .map(|plan| Command::DanmakuPlan { plan }),
            _ => None,
        })
    }
    pub(super) async fn command(&self, session: &str, command: Command) -> Result<Value> {
        if matches!(command, Command::Destroy) {
            self.release_media_session(session)?;
        }
        let command = self
            .bridge
            .lock()
            .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?
            .command(session, command)?;
        let mut eval = document::eval(COMMAND_BRIDGE);
        eval.send(&command)?;
        let reply = timeout(Duration::from_secs(2), eval.recv::<Value>()).await;
        command.validate_reply(&reply??)
    }
    pub async fn select_track(
        &self,
        session: &str,
        revision: u64,
        kind: TrackKind,
        id: Option<u64>,
    ) -> Result<TrackSnapshot> {
        anyhow::ensure!(self.render_is_current(session), "播放会话已过期");
        let reply = self
            .command(session, Command::SelectTrack { revision, kind, id })
            .await?;
        anyhow::ensure!(!self.shutdown.is_cancelled(), "播放器正在关闭");
        self.bridge
            .lock()
            .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?
            .accept_track_reply(session, serde_json::from_value(reply)?)
    }
    fn finish_sr_mode(&self, session: &str, applied: bool) -> Result<(Decision, Option<Value>)> {
        anyhow::ensure!(!self.shutdown.is_cancelled(), "播放器正在关闭");
        let mut gate = self
            .bridge
            .lock()
            .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?;
        anyhow::ensure!(
            gate.active_session().as_deref() == Some(session),
            "播放会话已过期"
        );
        let pending = gate
            .pending_decision()
            .ok_or_else(|| anyhow::anyhow!("超分切换已结束"))?;
        let settings = if applied {
            Some(
                self.store
                    .save_settings(&json!({"superResolution":pending.mode}))?,
            )
        } else {
            None
        };
        Ok((gate.finish_mode(session, applied)?, settings))
    }
    pub async fn select_super_resolution(
        &self,
        session: &str,
        mode: Mode,
    ) -> Result<(Decision, Value)> {
        anyhow::ensure!(self.render_is_current(session), "播放会话已过期");
        let plan = self
            .bridge
            .lock()
            .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?
            .prepare_mode(session, mode)?;
        let result = self
            .command(
                session,
                Command::SrPlan {
                    plan,
                    context: None,
                },
            )
            .await
            .and_then(|reply| {
                anyhow::ensure!(reply == true, "当前播放器未应用超分计划");
                self.finish_sr_mode(session, true)
            });
        match result {
            Ok((plan, Some(settings))) => Ok((plan, settings)),
            Ok(_) => anyhow::bail!("超分设置未保存"),
            Err(error) => {
                if self.render_is_current(session) {
                    let (plan, _) = self.finish_sr_mode(session, false)?;
                    let restored = self
                        .command(
                            session,
                            Command::SrPlan {
                                plan,
                                context: None,
                            },
                        )
                        .await;
                    if !restored.as_ref().is_ok_and(|reply| *reply == true) {
                        return Err(error.context("恢复原超分计划失败，请重试播放"));
                    }
                }
                Err(error)
            }
        }
    }
    fn sr_plan_is_current(&self, session: &str, plan: &Decision) -> bool {
        self.render_is_current(session)
            && self
                .bridge
                .lock()
                .is_ok_and(|gate| !gate.mode_pending() && gate.policy_snapshot() == *plan)
    }
    fn release_media_session(&self, session: &str) -> Result<()> {
        self.media.release_transport_session(session)?;
        self.media.release_torrent_session(session)?;
        self.media.release_flv_session(session)
    }
    pub async fn playable(
        &self,
        address: &str,
        session: &str,
        owner: &tokio_util::sync::CancellationToken,
    ) -> Result<String> {
        if crate::media::is_live_transport(address) {
            let proxy = self
                .proxy
                .get_or_try_init(|| self.media.start_proxy())
                .await?;
            return self.media.transport_source(address, proxy, session, owner);
        }
        if crate::http::is_http_url(address) {
            let proxy = self
                .proxy
                .get_or_try_init(|| self.media.start_proxy())
                .await?;
            if let Some(source) = self.media.torrent_source(address, proxy, session, owner)? {
                return Ok(source);
            }
            Ok(proxy.url(address))
        } else {
            anyhow::bail!(
                "内置播放器不支持此协议：{}，请尝试其他线路",
                address.split(':').next().unwrap_or("未知")
            );
        }
    }
    async fn flv_source(&self, address: &str, session: &str) -> Result<Option<Value>> {
        let proxy = self
            .proxy
            .get_or_try_init(|| self.media.start_proxy())
            .await?;
        self.media.flv_source(address, proxy, session)
    }
}

pub(super) fn install(mut ui: Ui) {
    let desktop = dioxus::desktop::use_window();
    let fullscreen_size = use_hook(|| Rc::new(Cell::new(None)));
    let fullscreen_window = desktop.clone();
    let fullscreen_restore = fullscreen_size.clone();
    use_future(move || {
        let window = fullscreen_window.clone();
        let restore = fullscreen_restore.clone();
        async move {
            // WebView2 changes the DOM surface without expanding its host window.
            let mut events = document::eval(FULLSCREEN_BRIDGE);
            while let Ok(fullscreen) = events.recv::<bool>().await {
                if fullscreen == window.fullscreen().is_some() {
                    continue;
                }
                if fullscreen {
                    restore.set(Some(
                        window.inner_size().to_logical::<f64>(window.scale_factor()),
                    ));
                }
                window.set_fullscreen(fullscreen);
                if !fullscreen {
                    restore.set(None);
                }
            }
        }
    });
    use_future(move || async move {
        let mut libraries = String::new();
        let shaders = format!(
            "window.__crayonSRShaders={};",
            json!({"easu":SR_EASU,"rcas":SR_RCAS})
        );
        for (global, source) in [
            ("Artplayer", ARTPLAYER),
            ("Hls", HLS),
            ("mpegts", MPEGTS),
            ("shaka", SHAKA),
            ("__crayonSRShaders", shaders.as_str()),
            ("__crayonAttachSuperResolution", SR_RENDERER),
            ("__crayonCreatePlayer", PLAYER_ADAPTERS),
        ] {
            libraries.push_str(&format!(
                "if(!window[{0}]){{const el=document.createElement('script');el.textContent={1};document.head.append(el);}}",
                json!(global), json!(source)
            ));
        }
        let mut events = document::eval(&format!(
            "window.__crayonSend=(v)=>dioxus.send(v);window.__crayonPlayers??=new Map();{libraries};await new Promise(()=>{{}});"
        ));
        while let Ok(event) = events.recv::<Value>().await {
            let svc = ui.backend();
            let accepted = svc
                .bridge
                .lock()
                .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))
                .and_then(|mut gate| gate.accept(event.clone()));
            let Some(Some(accepted)) = ui.report(accepted) else {
                continue;
            };
            let session = accepted.session.as_str();
            if matches!(accepted.kind, EventKind::Destroy) {
                ui.report(svc.release_media_session(session));
                ui.playback_controls.write().retire(session);
            }
            if let EventKind::SubtitleError { error } = &accepted.kind {
                ui.notify(error, "warn");
                continue;
            }
            if let EventKind::Tracks { tracks } = &accepted.kind {
                ui.playback_controls
                    .write()
                    .accept_tracks(session, tracks.clone());
                continue;
            }
            let Some(plan) = ui.report(svc.render_plan(&accepted)) else {
                continue;
            };
            if matches!(
                accepted.kind,
                EventKind::SrSample { .. } | EventKind::SrReset | EventKind::Surface { .. }
            ) {
                if let Some(command) = plan
                    && svc.render_is_current(session)
                {
                    let decision = if let Command::SrPlan { plan, .. } = &command {
                        Some(plan.clone())
                    } else {
                        None
                    };
                    match svc.command(session, command).await {
                        Ok(applied) if applied == true => {
                            if let Some(plan) = decision
                                && svc.sr_plan_is_current(session, &plan)
                            {
                                ui.playback_controls.write().confirm_sr(session, plan);
                            }
                        }
                        Err(error) if svc.render_is_current(session) => {
                            eprintln!("[player] 渲染计划未应用：{error:#}")
                        }
                        _ => {}
                    }
                }
                continue;
            }
            let Some(outcome) = ui.report(svc.playback.event(&event, now())) else {
                continue;
            };
            let Some(event) = outcome.event else {
                continue;
            };
            let session = s(&event, "session");
            if let Some(action) = outcome.action {
                let command = if let Some(position) = action["seek"].as_f64() {
                    Some(Command::Seek { position })
                } else {
                    match action["recover"].as_str() {
                        Some("startLoad") => Some(Command::Recover {
                            action: Recovery::StartLoad,
                        }),
                        Some("recoverMediaError") => Some(Command::Recover {
                            action: Recovery::RecoverMediaError,
                        }),
                        _ => None,
                    }
                };
                if let Some(command) = command {
                    ui.report(svc.command(&session, command).await);
                }
            }
            if s(&event, "event") == "levels" {
                let levels = array(&event["levels"]);
                if let Some((index, _)) = levels.iter().enumerate().max_by(|(_, a), (_, b)| {
                    number(&a["height"], 0.0)
                        .total_cmp(&number(&b["height"], 0.0))
                        .then_with(|| {
                            number(&a["bitrate"], 0.0).total_cmp(&number(&b["bitrate"], 0.0))
                        })
                }) {
                    ui.report(
                        svc.command(&session, Command::SelectQuality { index })
                            .await,
                    );
                }
            }
            if outcome.saved {
                ui.refresh_library();
            }
            if s(&event, "event") != "timeupdate" {
                ui.player_event.set(event);
            }
        }
    });
    let close_svc = ui.backend();
    let close_window = desktop.clone();
    let closing = use_hook(|| Arc::new(AtomicBool::new(false)));
    use_hook(move || {
        desktop.set_close_behavior(dioxus::desktop::WindowCloseBehaviour::WindowHides);
    });
    dioxus::desktop::use_wry_event_handler(move |event, _| {
        use dioxus::desktop::tao::event::{Event, WindowEvent};
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            if closing.swap(true, Ordering::SeqCst) {
                return;
            }
            let svc = close_svc.clone();
            svc.shutdown.cancel();
            let window = close_window.clone();
            let size = fullscreen_size
                .get()
                .unwrap_or_else(|| window.inner_size().to_logical::<f64>(window.scale_factor()));
            spawn(async move {
                let session = svc.active_session();
                if let Some(session) = session {
                    match svc.command(&session, Command::Snapshot).await {
                        Ok(mut event) => {
                            event["session"] = json!(session);
                            event["event"] = json!("destroy");
                            if let Err(error) = svc.playback.event(&event, now()) {
                                eprintln!("[history] 退出保存失败：{error:#}");
                            }
                        }
                        Err(error) => {
                            eprintln!("[history] 读取最终进度失败，保存最近进度：{error:#}")
                        }
                    }
                }
                if let Err(error) = svc.playback.finish() {
                    eprintln!("[history] 保存最近进度失败：{error:#}");
                }
                if let Err(error) = svc
                    .store
                    .save_settings(&json!({"window":{"width":size.width,"height":size.height}}))
                {
                    eprintln!("[window] 保存失败：{error:#}");
                }
                if let Err(error) = svc.catalogue.spider.stop().await {
                    eprintln!("[spider] 退出失败：{error:#}");
                }
                if let Err(error) = svc.media.shutdown_torrents().await {
                    eprintln!("[download] 退出清理失败：{error:#}");
                }
                window.set_close_behavior(dioxus::desktop::WindowCloseBehaviour::WindowCloses);
                window.close();
            });
        }
    });
}

const FULLSCREEN_BRIDGE: &str = r#"
const changed = () => dioxus.send(!!document.fullscreenElement);
document.addEventListener('fullscreenchange', changed);
changed();
await new Promise(() => {});
"#;

const COMMAND_BRIDGE: &str = r#"
const command = await dioxus.recv();
dioxus.send(await window.__crayonCommand(command));
"#;

fn subtitle_config(subtitle: Option<crate::subtitle::SubtitleTrack>) -> Result<Value> {
    if let Some(track) = &subtitle {
        track.validate()?;
    }
    Ok(serde_json::to_value(subtitle)?)
}

#[component]
pub(super) fn PlayerSurface(
    address: String,
    #[props(default = true)] autoplay: bool,
    #[props(default)] kind: String,
    #[props(default)] live: bool,
    #[props(default)] entry: Value,
    #[props(default)] subtitle: Option<crate::subtitle::SubtitleTrack>,
    #[props(default)] class: String,
    onsession: EventHandler<String>,
    onready: EventHandler<String>,
) -> Element {
    let mut ui = use_context::<Ui>();
    let live = live || crate::media::is_live_transport(&address);
    let entry = if live { Value::Null } else { entry };
    let session = use_hook(|| uuid::Uuid::new_v4().to_string());
    let id = format!("player-{session}");
    let cleanup = session.clone();
    let cleanup_svc = ui.backend();
    let cleanup_address = address.clone();
    let cancel = use_hook(move || ui.backend().shutdown.child_token());
    let stop = cancel.clone();
    use_drop(move || {
        stop.cancel();
        ui.playback_controls.write().retire(&cleanup);
        if let Err(error) = cleanup_svc.release_media_session(&cleanup) {
            eprintln!("[player] 释放播放会话失败：{error:#}");
        }
        if let Err(error) = cleanup_svc.media.release_flv(&cleanup_address) {
            eprintln!("[player] 释放分段媒体会话失败：{error:#}");
        }
        dioxus::core::spawn_forever(async move {
            if let Err(error) = cleanup_svc.command(&cleanup, Command::Destroy).await {
                eprintln!("[player] 销毁会话失败：{error:#}");
            }
        });
    });
    let raw = address.clone();
    let session2 = session.clone();
    rsx! { div { id: "{id}", class: "{class}", onmounted: move |_| {
        let address = raw.clone(); let entry = entry.clone(); let subtitle = subtitle.clone(); let session = session2.clone(); let id = id.clone(); let kind = kind.clone(); let cancel = cancel.clone();
        onsession.call(session.clone());
        onready.call(String::new());
        spawn(async move {
            let svc = ui.backend();
            if cancel.is_cancelled() { return; }
            if ui.report(svc.playback.attach(&session, entry)).is_none() { return; }
            let mode = Mode::parse(&s(&ui.settings.peek(), "superResolution"));
            if ui.report(svc.begin_player(&session, mode)).is_none() { return; }
            ui.playback_controls.set(PlaybackControls::begin(&session, mode));
            let mut kind = if let Some(kind) = crate::media::live_transport_kind(&address) { kind.to_owned() } else if kind.is_empty() || kind == "unknown" { crate::media_probe::kind_from_url(&address).to_owned() } else { kind };
            if kind == "unknown"
                && let Ok(probe) = svc.media.inspect(&address, &cancel).await {
                kind = s(&probe, "kind");
            }
            if cancel.is_cancelled() { return; }
            let proxy = match svc.playable(&address, &session, &cancel).await {
                Ok(value) => value,
                Err(error) => { ui.player_event.set(json!({"session":session,"event":"error","at":now(),"error":error.to_string()})); ui.notify(format!("{error:#}"), "danger"); return; }
            };
            if cancel.is_cancelled() { return; }
            let request_id = uuid::Uuid::new_v4().to_string();
            let Some(media_source) = ui.report(svc.flv_source(&address, &session).await) else { return; };
            if media_source.is_some() && live { ui.notify("FLV 多段计划不能用于直播", "danger"); return; }
            let Some(subtitle) = ui.report(subtitle_config(subtitle)) else { return; };
            let mut config = json!({"bridgeVersion":VERSION,"requestId":request_id,"session":session,"id":id,"mediaDataSource":media_source,"autoplay":autoplay,"subtitle":subtitle,"accent":ui.settings.peek()["accent"]});
            merge(&mut config, &source_config(&address, &proxy, &kind, live));
            let mut eval = document::eval(PLAYER_BRIDGE);
            if let Err(error) = eval.send(config) { ui.notify(format!("播放器初始化失败：{error}"), "danger"); return; }
            let result = eval.recv::<Value>().await;
            if cancel.is_cancelled() { return; }
            match result {
                Ok(result) if result["ok"] == true && result["version"] == VERSION && result["session"] == session && result["requestId"] == request_id => onready.call(session),
                Ok(result) if result["ok"] != true => { ui.player_event.set(json!({"session":session,"event":"error","at":now(),"error":result["error"]})); ui.notify(s(&result, "error"), "danger"); },
                Err(error) => ui.notify(format!("播放器桥接失败：{error}"), "danger"), _ => {}
            }
        });
    } } }
}

fn source_config(address: &str, proxy: &str, kind: &str, live: bool) -> Value {
    let transport = crate::media::is_live_transport(address);
    json!({
        "url":proxy,
        "sourceUrl":if transport { proxy } else { address },
        "kind":crate::media::live_transport_kind(address).unwrap_or(kind),
        "live":live || transport,
    })
}

// 只封装 WebView DOM 与第三方媒体组件；选线、续播、重试和持久化由 Rust 决定。
const PLAYER_BRIDGE: &str = r#"
const cfg=await dioxus.recv();
try {
  if(cfg.bridgeVersion!==1)throw new Error('播放桥版本无效');
  if(!document.getElementById(cfg.id)||window.__crayonSuspendedSessions?.has(cfg.session))throw new Error('播放器会话已失效');
  for(const [session,old] of window.__crayonPlayers||[])if(session!==cfg.session)old.destroy(false);
  const art=window.__crayonCreatePlayer(cfg);
  if(!art||art.isDestroy||window.__crayonPlayers?.get(cfg.session)!==art)throw new Error('播放器未就绪');
  dioxus.send({ok:true,version:1,session:cfg.session,requestId:cfg.requestId});
}catch{dioxus.send({ok:false,version:1,session:cfg.session,requestId:cfg.requestId,error:'播放器初始化失败，请重试或检查媒体诊断'});}
"#;

#[cfg(test)]
mod subtitle_adapter_tests {
    use super::*;

    #[test]
    fn subtitle_config_preserves_the_resolved_vtt_track_and_rejects_unvalidated_urls() {
        let url = format!(
            "data:text/vtt;base64,{}",
            base64::engine::general_purpose::STANDARD
                .encode("WEBVTT\n\n00:00.000 --> 00:10.000\nRust 原生字幕已显示\n")
        );
        let expected = json!({"url":url,"kind":"vtt","label":"字幕"});
        let resolved = json!({"ok":true,"subtitle":expected});
        let track = crate::subtitle::SubtitleTrack::from_result(&resolved).unwrap();
        assert_eq!(subtitle_config(track).unwrap(), expected);
        assert_eq!(subtitle_config(None).unwrap(), Value::Null);
        let invalid = crate::subtitle::SubtitleTrack {
            url: "https://subtitle.invalid/caption.vtt".into(),
            kind: "vtt".into(),
            label: "字幕".into(),
        };
        assert!(subtitle_config(Some(invalid)).is_err());
    }

    #[test]
    fn bound_subtitle_adapter_uses_csp_allowed_blob_after_player_readiness() {
        let connect = crate::webview_policy::CONTENT_SECURITY_POLICY
            .split(';')
            .find(|directive| directive.trim_start().starts_with("connect-src "))
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>();
        assert!(connect.contains(&"blob:"));
        assert!(!connect.contains(&"data:"));
        assert!(ARTPLAYER.contains("fetch(t.url)"));
        assert!(ARTPLAYER.contains("return this.textTrack?"));
        assert!(
            !PLAYER_ADAPTERS.contains("art.subtitle.switch(cfg.subtitle.url"),
            "ArtPlayer fetches subtitle URLs, so a Rust data URL violates connect-src"
        );
        assert!(PLAYER_ADAPTERS.contains("new Blob([bytes], { type: 'text/vtt' })"));
        assert!(PLAYER_ADAPTERS.contains("listen(art, 'ready', loadSubtitle)"));
        assert!(PLAYER_ADAPTERS.contains("track.addEventListener('error', subtitleFailure)"));
        assert!(PLAYER_ADAPTERS.contains("URL.revokeObjectURL(source)"));
    }
}

#[cfg(test)]
mod builtin_playback_tests {
    use super::*;

    #[test]
    fn playback_controls_retire_tracks_and_ignore_late_session_updates() {
        let tracks: TrackSnapshot = serde_json::from_value(json!({"revision":3,"audio":[{"id":1,"label":"原声","language":"zh","active":true}],"subtitles":[]})).unwrap();
        let mut controls = PlaybackControls::begin("first", Mode::Auto);
        controls.accept_tracks("first", tracks.clone());
        assert_eq!(controls.tracks.revision, 3);
        controls = PlaybackControls::begin("next", Mode::Off);
        controls.accept_tracks("first", tracks.clone());
        controls.confirm_sr("first", Policy::new(Mode::High).snapshot());
        controls.retire("first");
        assert_eq!(controls.session, "next");
        assert_eq!(controls.tracks, TrackSnapshot::default());
        assert_eq!(controls.super_resolution.as_ref().unwrap().mode, Mode::Off);
        controls.accept_tracks("next", tracks);
        controls.retire("next");
        assert!(controls.session.is_empty());
        assert!(controls.super_resolution.is_none());
        assert_eq!(controls.tracks, TrackSnapshot::default());
    }

    #[test]
    fn super_resolution_persists_only_confirmed_current_mode_changes() {
        let folder = tempfile::tempdir().unwrap();
        let svc = Services::new(Arc::new(Store::open(folder.path()).unwrap())).unwrap();
        svc.store
            .save_settings(&json!({"superResolution":"auto"}))
            .unwrap();
        svc.begin_player("first", Mode::Auto).unwrap();
        svc.bridge
            .lock()
            .unwrap()
            .prepare_mode("first", Mode::High)
            .unwrap();
        let (restored, settings) = svc.finish_sr_mode("first", false).unwrap();
        assert_eq!(restored.mode, Mode::Auto);
        assert!(settings.is_none());
        assert_eq!(svc.store.settings().unwrap()["superResolution"], "auto");
        svc.bridge
            .lock()
            .unwrap()
            .prepare_mode("first", Mode::Low)
            .unwrap();
        let (applied, settings) = svc.finish_sr_mode("first", true).unwrap();
        assert_eq!(applied.mode, Mode::Low);
        assert_eq!(settings.unwrap()["superResolution"], "low");
        svc.bridge
            .lock()
            .unwrap()
            .prepare_mode("first", Mode::High)
            .unwrap();
        svc.begin_player("next", Mode::Off).unwrap();
        assert!(svc.finish_sr_mode("first", true).is_err());
        assert_eq!(svc.store.settings().unwrap()["superResolution"], "low");
    }

    #[test]
    fn player_adapter_only_exports_raw_tracks_and_executes_typed_commands() {
        for removed in [
            "instance.setting",
            "art.setting",
            "emit('srMode'",
            "crayon-super-resolution",
            "crayon-audio",
            "crayon-subtitle",
        ] {
            assert!(
                !PLAYER_ADAPTERS.contains(removed),
                "仍有 JS 产品菜单：{removed}"
            );
        }
        for binding in [
            "emit('tracks'",
            "case 'selectTrack'",
            "cmd.revision !== tracks.revision",
            "cmd.id > list.length",
            "selectAudioTrack(list[cmd.id - 1])",
            "selectTextTrack(null)",
            "'variantchanged'",
            "'textchanged'",
        ] {
            assert!(
                PLAYER_ADAPTERS.contains(binding),
                "媒体桥合同缺失：{binding}"
            );
        }
    }

    #[tokio::test]
    async fn stream_sources_reach_the_bridge_as_opaque_live_sources_and_release_without_js() {
        let folder = tempfile::tempdir().unwrap();
        let svc = Services::new(Arc::new(Store::open(folder.path()).unwrap())).unwrap();
        for (index, address) in [
            "rtmp://example.invalid/live/private-stream?token=private-key",
            "rtsp://user:private-key@example.invalid/live",
            "udp://@239.1.2.3:5004",
            "rtp://@:5004",
        ]
        .into_iter()
        .enumerate()
        {
            let owner = svc.shutdown.child_token();
            let session = format!("stream-session-{index}");
            let proxy = svc.playable(address, &session, &owner).await.unwrap();
            let config = source_config(address, &proxy, "unknown", false);
            assert_eq!(config["url"], proxy);
            assert_eq!(config["sourceUrl"], proxy);
            assert_eq!(
                config["kind"],
                crate::media::live_transport_kind(address).unwrap()
            );
            assert_eq!(config["live"], true);
            assert!(!config.to_string().contains("private"));
            assert!(!config.to_string().contains(address));
            assert_eq!(
                reqwest::Client::new()
                    .head(&proxy)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                axum::http::StatusCode::OK
            );
            svc.release_media_session(&session).unwrap();
            assert_eq!(
                reqwest::Client::new()
                    .head(&proxy)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                axum::http::StatusCode::NOT_FOUND
            );
        }
        let http = source_config(
            "https://example.invalid/video.mp4",
            "http://127.0.0.1/proxy",
            "video",
            false,
        );
        assert_eq!(http["sourceUrl"], "https://example.invalid/video.mp4");
        assert_eq!(http["kind"], "video");
        assert_eq!(http["live"], false);
    }

    #[test]
    fn render_plans_stop_when_the_session_is_replaced_or_shutdown_starts() {
        let folder = tempfile::tempdir().unwrap();
        let svc = Services::new(Arc::new(Store::open(folder.path()).unwrap())).unwrap();
        let event: crate::player_contract::EventEnvelope = serde_json::from_value(
            json!({"version":VERSION,"session":"first","sequence":1,"event":"srReset"}),
        )
        .unwrap();
        svc.begin_player("first", Mode::Auto).unwrap();
        assert!(svc.render_plan(&event).unwrap().is_some());
        svc.begin_player("next", Mode::Auto).unwrap();
        assert!(svc.render_plan(&event).unwrap().is_none());
        svc.begin_player("first", Mode::Auto).unwrap();
        svc.shutdown.cancel();
        assert!(svc.render_plan(&event).unwrap().is_none());
    }

    #[test]
    fn desktop_runtime_binds_only_internal_playback_progress_and_cleanup() {
        let runtime = include_str!("runtime.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        for removed in [
            "mpv::",
            "ExternalPlayback",
            "svc.external",
            "suspend_player",
        ] {
            assert!(
                !runtime.contains(removed),
                "桌面运行时仍绑定外部路径：{removed}"
            );
        }
        for binding in [
            "svc.playback.attach",
            "svc.playback.event",
            "svc.playback.finish",
            "Command::Snapshot",
            "Command::Destroy",
        ] {
            assert!(runtime.contains(binding), "内置播放绑定丢失：{binding}");
        }
    }

    #[test]
    fn desktop_service_preserves_internal_resume_progress_and_final_save() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        let entry =
            json!({"siteKey":"fixture","vodId":"one","name":"测试影片","lineIndex":0,"epIndex":0});
        let mut previous = entry.clone();
        previous["position"] = json!(40);
        previous["duration"] = json!(120);
        store.record_history(previous).unwrap();
        let svc = Services::new(store.clone()).unwrap();
        svc.begin_player("first", Mode::Off).unwrap();
        svc.playback.attach("first", entry.clone()).unwrap();
        let event = |sequence, kind, position| json!({"version":VERSION,"session":"first","sequence":sequence,"event":kind,"position":position,"duration":120});
        let metadata = event(1, "loadedmetadata", 0);
        assert!(
            svc.bridge
                .lock()
                .unwrap()
                .accept(metadata.clone())
                .unwrap()
                .is_some()
        );
        let resumed = svc.playback.event(&metadata, 1000).unwrap();
        assert_eq!(resumed.action.unwrap()["seek"].as_f64(), Some(40.0));
        svc.playback.event(&event(2, "resumed", 40), 1001).unwrap();
        assert!(
            svc.playback
                .event(&event(3, "timeupdate", 75), 7000)
                .unwrap()
                .saved
        );
        svc.playback.event(&event(4, "pause", 78), 8000).unwrap();
        svc.playback.finish().unwrap();
        let history = store.read("history", json!([])).unwrap();
        assert_eq!(history[0]["position"].as_f64(), Some(78.0));
        assert_eq!(history[0]["duration"].as_f64(), Some(120.0));
        svc.playback.attach("next", entry).unwrap();
        let next = json!({"session":"next","event":"loadedmetadata","position":0,"duration":120});
        assert_eq!(
            svc.playback.event(&next, 9000).unwrap().action.unwrap()["seek"].as_f64(),
            Some(78.0)
        );
    }
}
