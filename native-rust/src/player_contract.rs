use crate::sr_policy::{Decision, Mode, Policy, Sample};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub const VERSION: u16 = 1;
const MAX_EVENT_BYTES: usize = 128 * 1024;
const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventEnvelope {
    pub version: u16,
    pub session: String,
    pub sequence: u64,
    #[serde(default)]
    pub position: f64,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub capturing: bool,
    #[serde(flatten)]
    pub kind: EventKind,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum EventKind {
    Loadedmetadata,
    Durationchange,
    Canplay,
    Playing,
    Timeupdate,
    Pause,
    Ended,
    Destroy,
    Resumed,
    CaptureStart,
    CaptureEnd,
    Levels {
        levels: Vec<Level>,
    },
    HlsError {
        fatal: bool,
        #[serde(rename = "errorType")]
        error_type: String,
    },
    SubtitleError {
        error: String,
    },
    Error {
        error: String,
        #[serde(default, rename = "errorCategory")]
        category: String,
        #[serde(default)]
        engine: String,
    },
    SrSample {
        sample: Sample,
    },
    Tracks {
        tracks: TrackSnapshot,
    },
    SrReset,
    Surface {
        width: f64,
        height: f64,
        rate: f64,
        playing: bool,
        seek: bool,
    },
}

#[derive(Debug, Deserialize)]
pub struct Level {
    #[serde(default)]
    pub height: f64,
    #[serde(default)]
    pub bitrate: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrackKind {
    Audio,
    Subtitle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaTrack {
    pub id: u64,
    pub label: String,
    pub language: String,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackSnapshot {
    pub revision: u64,
    pub audio: Vec<MediaTrack>,
    pub subtitles: Vec<MediaTrack>,
}
impl TrackSnapshot {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.revision > 0 && self.revision <= MAX_SEQUENCE,
            "轨道快照版本无效"
        );
        for group in [&self.audio, &self.subtitles] {
            let mut ids = HashSet::new();
            ensure!(
                group.len() <= 64 && group.iter().filter(|track| track.active).count() <= 1,
                "轨道列表无效"
            );
            for track in group {
                ensure!(
                    track.id > 0
                        && track.id <= MAX_SEQUENCE
                        && ids.insert(track.id)
                        && track.label.len() <= 256
                        && track.language.len() <= 64,
                    "轨道元数据无效"
                );
            }
        }
        Ok(())
    }
    fn contains(&self, kind: TrackKind, id: Option<u64>) -> bool {
        match (kind, id) {
            (TrackKind::Subtitle, None) => true,
            (TrackKind::Audio, Some(id)) => self.audio.iter().any(|track| track.id == id),
            (TrackKind::Subtitle, Some(id)) => self.subtitles.iter().any(|track| track.id == id),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Recovery {
    StartLoad,
    RecoverMediaError,
}

#[derive(Debug, Serialize)]
#[serde(tag = "command", rename_all = "camelCase")]
pub enum Command {
    Pause,
    Suspend,
    Snapshot,
    Seek {
        position: f64,
    },
    Recover {
        action: Recovery,
    },
    SelectQuality {
        index: usize,
    },
    SelectTrack {
        revision: u64,
        kind: TrackKind,
        id: Option<u64>,
    },
    Destroy,
    SrPlan {
        plan: Decision,
        context: Option<[f64; 4]>,
    },
    DanmakuPlan {
        plan: crate::danmaku_timeline::DisplayPlan,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandEnvelope {
    pub version: u16,
    pub session: String,
    pub request_id: String,
    pub sequence: u64,
    #[serde(flatten)]
    pub command: Command,
}
impl CommandEnvelope {
    pub fn validate_reply(&self, reply: &Value) -> Result<Value> {
        ensure!(
            reply["version"].as_u64() == Some(u64::from(VERSION)),
            "播放桥响应版本无效"
        );
        ensure!(
            reply["session"].as_str() == Some(self.session.as_str()),
            "播放桥响应会话不匹配"
        );
        ensure!(
            reply["requestId"].as_str() == Some(self.request_id.as_str()),
            "播放桥响应请求不匹配"
        );
        ensure!(
            reply["sequence"].as_u64() == Some(self.sequence),
            "播放桥响应序号不匹配"
        );
        ensure!(
            reply["ok"] == true,
            "播放命令失败：{}",
            reply["error"].as_str().unwrap_or("未知错误")
        );
        if matches!(
            self.command,
            Command::Pause | Command::Suspend | Command::Snapshot
        ) {
            let result = &reply["result"];
            ensure!(
                result["position"]
                    .as_f64()
                    .is_some_and(|v| v.is_finite() && v >= 0.0)
                    && result["duration"]
                        .as_f64()
                        .is_some_and(|v| v.is_finite() && v >= 0.0)
                    && result["capturing"].is_boolean(),
                "播放桥快照无效"
            );
        }
        if let Command::SelectTrack { revision, .. } = self.command {
            let tracks: TrackSnapshot = serde_json::from_value(reply["result"].clone())?;
            tracks.validate()?;
            ensure!(tracks.revision > revision, "轨道选择没有返回新快照");
        }
        Ok(reply["result"].clone())
    }
}

pub struct BridgeGate {
    session: Option<String>,
    event_sequence: u64,
    command_sequence: u64,
    policy: Policy,
    pending_policy: Option<Policy>,
    tracks: TrackSnapshot,
}
impl Default for BridgeGate {
    fn default() -> Self {
        Self {
            session: None,
            event_sequence: 0,
            command_sequence: 0,
            policy: Policy::new(Mode::Auto),
            pending_policy: None,
            tracks: TrackSnapshot::default(),
        }
    }
}
impl BridgeGate {
    pub fn begin(&mut self, session: &str, mode: Mode) -> Result<()> {
        ensure!(
            !session.is_empty() && session.len() <= 64,
            "播放桥会话标识无效"
        );
        self.session = Some(session.into());
        self.event_sequence = 0;
        self.policy = Policy::new(mode);
        self.pending_policy = None;
        self.tracks = TrackSnapshot::default();
        Ok(())
    }
    pub fn accept(&mut self, value: Value) -> Result<Option<EventEnvelope>> {
        ensure!(
            serde_json::to_vec(&value)?.len() <= MAX_EVENT_BYTES,
            "播放桥事件过大"
        );
        let event: EventEnvelope = serde_json::from_value(value)?;
        ensure!(event.version == VERSION, "不支持的播放桥协议版本");
        ensure!(
            !event.session.is_empty()
                && event.session.len() <= 64
                && event.sequence > 0
                && event.sequence <= MAX_SEQUENCE,
            "播放桥事件标识无效"
        );
        ensure!(
            event.position.is_finite()
                && event.position >= 0.0
                && event.duration.is_finite()
                && event.duration >= 0.0,
            "播放桥时间轴无效"
        );
        match &event.kind {
            EventKind::Tracks { tracks } => tracks.validate()?,
            EventKind::Levels { levels } => {
                ensure!(
                    levels.len() <= 64
                        && levels.iter().all(|v| v.height.is_finite()
                            && v.height >= 0.0
                            && v.bitrate.is_finite()
                            && v.bitrate >= 0.0),
                    "播放桥清晰度列表无效"
                );
            }
            EventKind::Error {
                error,
                category,
                engine,
            } => ensure!(
                error.len() <= 8192 && category.len() <= 64 && engine.len() <= 64,
                "播放桥错误内容过大"
            ),
            EventKind::HlsError { error_type, .. } => {
                ensure!(error_type.len() <= 64, "播放桥错误类型无效")
            }
            EventKind::SubtitleError { error } => ensure!(error.len() <= 8192, "字幕错误内容过大"),
            EventKind::SrSample { sample } => ensure!(
                sample.now.is_finite() && sample.now >= 0.0,
                "超分采样时间无效"
            ),
            EventKind::Surface {
                width,
                height,
                rate,
                ..
            } => ensure!(
                width.is_finite()
                    && *width >= 0.0
                    && *width <= 16384.0
                    && height.is_finite()
                    && *height >= 0.0
                    && *height <= 16384.0
                    && rate.is_finite()
                    && *rate > 0.0
                    && *rate <= 16.0,
                "播放表面采样无效"
            ),
            _ => {}
        }
        if self.session.as_deref() != Some(event.session.as_str())
            || event.sequence <= self.event_sequence
        {
            return Ok(None);
        }
        self.event_sequence = event.sequence;
        if let EventKind::Tracks { tracks } = &event.kind {
            if tracks.revision <= self.tracks.revision {
                return Ok(None);
            }
            self.tracks = tracks.clone();
        }
        if matches!(event.kind, EventKind::Destroy) {
            self.session = None;
            self.pending_policy = None;
            self.tracks = TrackSnapshot::default();
        }
        Ok(Some(event))
    }
    pub fn command(&mut self, session: &str, command: Command) -> Result<CommandEnvelope> {
        ensure!(
            self.session.as_deref() == Some(session)
                || (matches!(command, Command::Destroy)
                    && !session.is_empty()
                    && session.len() <= 64),
            "播放命令会话已过期"
        );
        if let Command::Seek { position } = command {
            ensure!(position.is_finite() && position >= 0.0, "跳转位置无效");
        }
        if let Command::SelectTrack { revision, kind, id } = &command {
            ensure!(
                *revision > 0
                    && *revision == self.tracks.revision
                    && self.tracks.contains(*kind, *id),
                "轨道选择已过期或不存在"
            );
        }
        if self.command_sequence >= MAX_SEQUENCE {
            bail!("播放命令序号已耗尽");
        }
        self.command_sequence += 1;
        Ok(CommandEnvelope {
            version: VERSION,
            session: session.into(),
            request_id: uuid::Uuid::new_v4().to_string(),
            sequence: self.command_sequence,
            command,
        })
    }
    pub fn sample(&mut self, sample: &Sample) -> Decision {
        if self.mode_pending() {
            self.policy.snapshot()
        } else {
            self.policy.update(sample)
        }
    }
    pub fn prepare_mode(&mut self, session: &str, mode: Mode) -> Result<Decision> {
        ensure!(self.session.as_deref() == Some(session), "播放会话已过期");
        ensure!(self.pending_policy.is_none(), "超分切换尚未完成");
        let mut preview = self.policy.clone();
        let plan = preview.set_mode(mode);
        self.pending_policy = Some(preview);
        Ok(plan)
    }
    pub fn finish_mode(&mut self, session: &str, applied: bool) -> Result<Decision> {
        ensure!(self.session.as_deref() == Some(session), "播放会话已过期");
        let pending = self
            .pending_policy
            .take()
            .ok_or_else(|| anyhow::anyhow!("超分切换已结束"))?;
        if applied {
            self.policy = pending;
        }
        Ok(self.policy.snapshot())
    }
    pub fn mode_pending(&self) -> bool {
        self.pending_policy.is_some()
    }
    pub fn pending_decision(&self) -> Option<Decision> {
        self.pending_policy.as_ref().map(Policy::snapshot)
    }
    pub fn policy_snapshot(&self) -> Decision {
        self.policy.snapshot()
    }
    pub fn tracks(&self) -> TrackSnapshot {
        self.tracks.clone()
    }
    pub fn accept_track_reply(
        &mut self,
        session: &str,
        tracks: TrackSnapshot,
    ) -> Result<TrackSnapshot> {
        ensure!(self.session.as_deref() == Some(session), "播放会话已过期");
        tracks.validate()?;
        if tracks.revision > self.tracks.revision {
            self.tracks = tracks;
        }
        Ok(self.tracks.clone())
    }
    pub fn reset_policy(&mut self) -> Decision {
        if self.mode_pending() {
            self.policy.snapshot()
        } else {
            self.policy.reset()
        }
    }
    pub fn active_session(&self) -> Option<String> {
        self.session.clone()
    }
}
