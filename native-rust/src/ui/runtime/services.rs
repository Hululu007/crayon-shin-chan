use crate::{
    catalogue::Catalogue,
    danmaku::DanmakuService,
    danmaku_timeline::{DanmakuOptions, FrameInput, Timeline},
    live::Live,
    media::{Media, MediaProxy},
    model::now,
    playback::Playback,
    player_contract::{BridgeGate, Command, EventKind, TrackKind, TrackSnapshot},
    source_danmaku::SourceDanmaku,
    sources::Sources,
    sr_policy::{Decision, Mode},
    storage::Store,
};
use anyhow::Result;
use dioxus::prelude::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::time::{Duration, timeout};

pub(in crate::ui) struct Services {
    pub store: Arc<Store>,
    pub sources: Arc<Sources>,
    pub catalogue: Arc<Catalogue>,
    pub danmaku: DanmakuService,
    pub source_danmaku: SourceDanmaku,
    pub media: Arc<Media>,
    pub live: Arc<Live>,
    pub shutdown: tokio_util::sync::CancellationToken,
    proxy: tokio::sync::OnceCell<MediaProxy>,
    pub(super) playback: Playback,
    pub(super) bridge: Mutex<BridgeGate>,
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
    pub(super) fn accept_player_event(
        &self,
        event: &Value,
    ) -> Result<Option<crate::player_contract::EventEnvelope>> {
        self.bridge
            .lock()
            .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?
            .accept(event.clone())
    }
    pub(super) fn attach_playback(&self, session: &str, entry: Value) -> Result<()> {
        self.playback.attach(session, entry)
    }
    pub(super) fn playback_event(&self, event: &Value) -> Result<crate::playback::Outcome> {
        self.playback.event(event, now())
    }
    pub(super) fn finish_playback(&self) -> Result<()> {
        self.playback.finish()
    }
    pub(super) fn render_is_current(&self, session: &str) -> bool {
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
    pub(super) fn begin_player(&self, session: &str, mode: Mode) -> Result<()> {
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
    pub(super) fn render_plan(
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
    pub(in crate::ui) async fn command(&self, session: &str, command: Command) -> Result<Value> {
        if matches!(command, Command::Destroy) {
            self.release_media_session(session)?;
        }
        let command = self
            .bridge
            .lock()
            .map_err(|_| anyhow::anyhow!("播放桥状态锁异常"))?
            .command(session, command)?;
        let mut eval = document::eval(super::COMMAND_BRIDGE);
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
    pub(super) fn finish_sr_mode(
        &self,
        session: &str,
        applied: bool,
    ) -> Result<(Decision, Option<Value>)> {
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
    pub(super) fn sr_plan_is_current(&self, session: &str, plan: &Decision) -> bool {
        self.render_is_current(session)
            && self
                .bridge
                .lock()
                .is_ok_and(|gate| !gate.mode_pending() && gate.policy_snapshot() == *plan)
    }
    pub(super) fn release_media_session(&self, session: &str) -> Result<()> {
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
    pub(super) async fn flv_source(&self, address: &str, session: &str) -> Result<Option<Value>> {
        let proxy = self
            .proxy
            .get_or_try_init(|| self.media.start_proxy())
            .await?;
        self.media.flv_source(address, proxy, session)
    }
}
