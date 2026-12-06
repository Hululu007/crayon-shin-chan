//! Explicit desktop-fixture entry point. The product launcher never calls this module.
use super::*;
use crate::player_contract::Command;
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Instant};
use tokio::time::{Duration, sleep, timeout};

mod controls;

const SEGMENT_SECONDS: f64 = 33.042;
const TOTAL_SECONDS: f64 = SEGMENT_SECONDS * 2.0;

#[derive(Clone)]
struct Check {
    output: std::path::PathBuf,
    nonce: String,
}

#[derive(Clone, PartialEq)]
struct Mount {
    generation: u8,
    address: String,
    kind: String,
    entry: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    position: f64,
    duration: f64,
    paused: bool,
    capturing: bool,
    video_width: u32,
    video_height: u32,
    ready_state: u8,
    total_video_frames: u64,
    dropped_video_frames: u64,
}
impl Snapshot {
    fn parse(value: Value) -> Result<Self> {
        let snapshot: Self = serde_json::from_value(value)
            .context("真实视频快照缺少尺寸、readyState 或 getVideoPlaybackQuality 帧统计")?;
        ensure!(
            snapshot.position.is_finite()
                && snapshot.position >= 0.0
                && snapshot.duration.is_finite()
                && snapshot.duration >= 0.0
                && snapshot.position <= snapshot.duration + 0.5
                && snapshot.ready_state <= 4
                && snapshot.dropped_video_frames <= snapshot.total_video_frames,
            "真实视频快照数值无效"
        );
        Ok(snapshot)
    }
    fn decoded(&self) -> bool {
        self.video_width > 0
            && self.video_height > 0
            && self.ready_state >= 2
            && self.presented_frames() > 0
            && !self.capturing
            && (self.duration - TOTAL_SECONDS).abs() < 2.0
    }
    fn presented_frames(&self) -> u64 {
        self.total_video_frames
            .saturating_sub(self.dropped_video_frames)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    at_ms: u64,
    snapshot: Snapshot,
}
#[derive(Deserialize, Serialize)]
struct Stage {
    name: String,
    session: String,
    samples: Vec<Sample>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    version: u8,
    nonce: String,
    ok: bool,
    error: Option<String>,
    stages: Vec<Stage>,
    destroyed_session: String,
    history: Value,
    controls: Value,
    cleanup: bool,
}

/// Launch only from the fixture's explicit child mode, using its isolated TEMP store.
pub fn launch(data: &Path, output: &Path, nonce: &str) -> Result<()> {
    ensure!(cfg!(windows), "真实 WebView2 验收仅支持 Windows");
    uuid::Uuid::parse_str(nonce).context("验收 nonce 无效")?;
    let data = data.canonicalize()?;
    let temporary = std::env::temp_dir().canonicalize()?;
    ensure!(
        data != temporary && data.starts_with(&temporary),
        "验收数据必须位于独立 TEMP 子目录"
    );
    ensure!(
        output
            .file_name()
            .is_some_and(|name| name == "playback-check.json")
            && output
                .parent()
                .context("验收结果缺少目录")?
                .canonicalize()?
                == data
            && !output.exists(),
        "验收结果必须是独立数据目录内的新建报告"
    );
    let store = Arc::new(Store::open(&data)?);
    let config = desktop_config(&store)?;
    let services = Arc::new(Services::new(store)?);
    dioxus::LaunchBuilder::desktop()
        .with_cfg(config)
        .with_context(services)
        .with_context(Check {
            output: output.into(),
            nonce: nonce.into(),
        })
        .launch(PlaybackCheck);
    Ok(())
}

#[allow(non_snake_case)]
fn PlaybackCheck() -> Element {
    let svc = use_context::<Arc<Services>>();
    let check = use_context::<Check>();
    let ui = use_ui(
        svc.clone(),
        svc.store.settings().unwrap_or_else(|_| json!({})),
        Page::Home,
        true,
    );
    use_context_provider(|| ui);
    runtime::install(ui);
    let mut mount = use_signal(|| None::<Mount>);
    let mut ready = use_signal(String::new);
    let window = dioxus::desktop::use_window();
    use_future(move || {
        let check = check.clone();
        let window = window.clone();
        async move {
            let mut report = Report {
                version: 1,
                nonce: check.nonce,
                ok: false,
                error: None,
                stages: Vec::new(),
                destroyed_session: String::new(),
                history: Value::Null,
                controls: Value::Null,
                cleanup: false,
            };
            let outcome =
                timeout(Duration::from_secs(95), run(ui, mount, ready, &mut report)).await;
            match outcome {
                Ok(Ok(())) => report.ok = true,
                Ok(Err(error)) => report.error = Some(format!("{error:#}")),
                Err(_) => report.error = Some("真实多段 FLV 桌面验收超过 95 秒期限".into()),
            }
            let cleanup = async {
                let svc = ui.backend();
                if let Some(session) = svc.active_session() {
                    svc.command(&session, Command::Destroy).await?;
                }
                mount.set(None);
                svc.shutdown.cancel();
                svc.catalogue.spider.stop().await?;
                Ok::<_, anyhow::Error>(())
            };
            match timeout(Duration::from_secs(5), cleanup).await {
                Ok(Ok(())) => report.cleanup = true,
                failure => {
                    report.ok = false;
                    report.error = Some(format!(
                        "播放器清理失败：{failure:?}；此前结果：{:?}",
                        report.error
                    ));
                }
            }
            let result = serde_json::to_vec_pretty(&report)
                .map_err(anyhow::Error::from)
                .and_then(|bytes| {
                    std::fs::write(&check.output, bytes).map_err(anyhow::Error::from)
                });
            if let Err(error) = result {
                eprintln!("[FAIL] 无法保存桌面验收证据：{error:#}");
            }
            window.set_close_behavior(dioxus::desktop::WindowCloseBehaviour::WindowCloses);
            window.close();
        }
    });
    let current = mount.read().clone();
    rsx! { div { class: "app-shell",
        main { class: "page", style: "width:100%;padding:24px",
            h1 { "Rust 真实双段 FLV 播放验收" }
            p { "Rust 正在验证真实解码帧、跨段时钟、回跳和历史续播。验收结束后自动关闭。" }
            if let Some(current) = current {
                runtime::PlayerSurface { key: "fixture-{current.generation}", address: current.address, kind: current.kind, entry: current.entry, class: "player-stage",
                    onsession: move |_| ready.set(String::new()), onready: move |session| ready.set(session) }
            }
            Toasts {}
        }
    } }
}

async fn resolve(ui: Ui, generation: u8) -> Result<Mount> {
    let svc = ui.backend();
    let result = svc
        .media
        .resolve(
            &crate::spider::make_url("rust-dash", "B站", "43+200+32+真实双段FLV"),
            &json!({"siteKey":"rust-dash"}),
            &svc.shutdown,
        )
        .await?;
    let address = s(&result, "url");
    ensure!(
        result["ok"] == true && address.starts_with("https://crayon-inline.invalid/flv/"),
        "本地 Bili 适配器没有返回真实双段 FLV 计划"
    );
    Ok(Mount {
        generation,
        address,
        kind: "flv".into(),
        entry: json!({"siteKey":"rust-dash","siteName":"Rust Bili FLV 验收","vodId":"43","name":"真实双段 FLV","lineIndex":0,"epIndex":0,"epName":"真实双段FLV"}),
    })
}

fn player_error(ui: Ui) -> Result<()> {
    let event = ui.player_event.peek();
    ensure!(
        event["event"] != "error",
        "真实播放器错误：{}",
        s(&event, "error")
    );
    Ok(())
}
async fn wait_ready(ui: Ui, ready: Signal<String>) -> Result<String> {
    timeout(Duration::from_secs(15), async {
        loop {
            player_error(ui)?;
            let session = ready.peek().clone();
            if !session.is_empty() {
                return Ok(session);
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("真实 PlayerSurface 未在 15 秒内就绪")?
}
async fn sample(ui: Ui, session: &str, clock: Instant) -> Result<Sample> {
    player_error(ui)?;
    let snapshot = Snapshot::parse(ui.backend().command(session, Command::Snapshot).await?)?;
    Ok(Sample {
        at_ms: clock.elapsed().as_millis() as u64,
        snapshot,
    })
}
async fn collect(
    ui: Ui,
    session: &str,
    clock: Instant,
    seconds: u64,
    mut accept: impl FnMut(&Snapshot) -> bool,
) -> Result<Vec<Sample>> {
    timeout(Duration::from_secs(seconds), async {
        let mut samples = Vec::new();
        loop {
            let next = sample(ui, session, clock).await?;
            let done = accept(&next.snapshot);
            samples.push(next);
            if done {
                return Ok(samples);
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("真实视频帧或时间轴未在阶段期限内推进")?
}
async fn progress(ui: Ui, session: &str, clock: Instant, first: Sample) -> Result<Vec<Sample>> {
    let position = first.snapshot.position;
    let frames = first.snapshot.presented_frames();
    let mut samples = vec![first];
    samples.extend(
        collect(ui, session, clock, 10, |next| {
            next.decoded()
                && !next.paused
                && next.position >= position + 0.4
                && next.presented_frames() >= frames + 3
        })
        .await?,
    );
    Ok(samples)
}
fn stage(report: &mut Report, name: &str, session: &str, samples: Vec<Sample>) {
    report.stages.push(Stage {
        name: name.into(),
        session: session.into(),
        samples,
    });
}
async fn history(ui: Ui, paused: f64) -> Result<Value> {
    timeout(Duration::from_secs(5), async {
        loop {
            let saved = array(&ui.backend().store.read("history", json!([]))?)
                .into_iter()
                .find(|entry| {
                    entry["siteKey"] == "rust-dash"
                        && entry["vodId"] == "43"
                        && entry["lineIndex"] == 0
                        && entry["epIndex"] == 0
                });
            if let Some(saved) = saved
                && (number(&saved["position"], -100.0) - paused.floor()).abs() <= 1.0
            {
                return Ok(saved);
            }
            player_error(ui)?;
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("真实 pause/destroy 事件没有持久化历史")?
}

async fn run(
    ui: Ui,
    mut mount: Signal<Option<Mount>>,
    mut ready: Signal<String>,
    report: &mut Report,
) -> Result<()> {
    let clock = Instant::now();
    ensure!(
        array(&ui.backend().store.read("history", json!([]))?).is_empty(),
        "验收必须从空历史开始，不能预置续播位置"
    );
    mount.set(Some(resolve(ui, 1).await?));
    let first_session = wait_ready(ui, ready).await?;
    let decoded = collect(ui, &first_session, clock, 25, |next| {
        next.decoded() && !next.paused && next.presented_frames() >= 3
    })
    .await?;
    let first = decoded.last().context("缺少首帧证据")?.clone();
    let mut initial = decoded;
    initial.extend(progress(ui, &first_session, clock, first).await?);
    stage(report, "initial", &first_session, initial);
    let frames = sample(ui, &first_session, clock)
        .await?
        .snapshot
        .presented_frames();
    ui.backend()
        .command(&first_session, Command::Seek { position: 31.8 })
        .await?;
    let before = collect(ui, &first_session, clock, 12, |next| {
        next.decoded()
            && !next.paused
            && next.position >= 31.6
            && next.position < SEGMENT_SECONDS - 0.1
            && next.presented_frames() > frames + 2
    })
    .await?;
    let mut across = vec![before.last().context("缺少跨段前证据")?.clone()];
    stage(report, "beforeBoundary", &first_session, before);
    across.extend(
        collect(ui, &first_session, clock, 12, |next| {
            next.decoded() && !next.paused && next.position > SEGMENT_SECONDS + 0.8
        })
        .await?,
    );
    let second_segment = across.last().context("缺少第二段起始帧证据")?.clone();
    across.extend(progress(ui, &first_session, clock, second_segment).await?);
    let frames = across
        .last()
        .context("缺少跨段后证据")?
        .snapshot
        .presented_frames();
    stage(report, "acrossBoundary", &first_session, across);
    ui.backend()
        .command(&first_session, Command::Seek { position: 5.0 })
        .await?;
    let back = collect(ui, &first_session, clock, 12, |next| {
        next.decoded()
            && !next.paused
            && next.position >= 4.8
            && next.position < 7.0
            && next.presented_frames() > frames + 2
    })
    .await?;
    let first = back.last().context("缺少回跳后证据")?.clone();
    let mut backward = back;
    backward.extend(progress(ui, &first_session, clock, first).await?);
    stage(report, "backwardSeek", &first_session, backward);
    let paused = Snapshot::parse(ui.backend().command(&first_session, Command::Pause).await?)?;
    ensure!(paused.paused, "真实 pause 命令没有暂停视频");
    report.history = history(ui, paused.position).await?;
    let mut paused_samples = vec![Sample {
        at_ms: clock.elapsed().as_millis() as u64,
        snapshot: paused,
    }];
    sleep(Duration::from_millis(500)).await;
    paused_samples.push(sample(ui, &first_session, clock).await?);
    stage(report, "paused", &first_session, paused_samples);
    ui.backend()
        .command(&first_session, Command::Destroy)
        .await?;
    mount.set(None);
    ready.set(String::new());
    sleep(Duration::from_millis(150)).await;
    ensure!(
        ui.backend()
            .command(&first_session, Command::Snapshot)
            .await
            .is_err(),
        "已销毁的真实视频仍可读取快照"
    );
    report.destroyed_session = first_session.clone();
    let expected = number(&report.history["position"], -100.0);
    mount.set(Some(resolve(ui, 2).await?));
    let restored_session = wait_ready(ui, ready).await?;
    ensure!(
        restored_session != first_session,
        "重挂没有生成独立播放会话"
    );
    // No seek command is sent after remount: runtime::install must restore real history.
    let restored = collect(ui, &restored_session, clock, 25, |next| {
        next.decoded()
            && !next.paused
            && next.position >= expected - 0.2
            && next.position < expected + 3.0
            && next.presented_frames() >= 3
    })
    .await?;
    let first = restored.last().context("缺少真实历史续播证据")?.clone();
    let mut resumed = restored;
    resumed.extend(progress(ui, &restored_session, clock, first).await?);
    stage(report, "resumed", &restored_session, resumed);
    validate(&serde_json::to_value(&*report)?, &report.nonce, false)?;
    report.controls = controls::run(ui, mount, ready, clock, &restored_session).await?;
    Ok(())
}

/// Parent verifies the measured stages, rather than treating child exit 0 as playback success.
pub fn validate_report(value: &Value, nonce: &str) -> Result<()> {
    validate(value, nonce, true)
}
fn validate(value: &Value, nonce: &str, finished: bool) -> Result<()> {
    let report: Report = serde_json::from_value(value.clone()).context("桌面验收报告结构无效")?;
    ensure!(
        report.version == 1 && report.nonce == nonce,
        "桌面验收报告版本或 nonce 不匹配"
    );
    if finished {
        ensure!(
            report.ok && report.cleanup && report.error.is_none(),
            "桌面验收失败：{}",
            report.error.as_deref().unwrap_or("未完成播放器清理")
        );
        controls::validate(&report.controls)?;
    }
    let names = [
        "initial",
        "beforeBoundary",
        "acrossBoundary",
        "backwardSeek",
        "paused",
        "resumed",
    ];
    ensure!(report.stages.len() == names.len(), "桌面验收阶段缺失");
    let mut previous_ms = 0;
    for (stage, expected) in report.stages.iter().zip(names) {
        ensure!(
            stage.name == expected && !stage.session.is_empty() && !stage.samples.is_empty(),
            "桌面验收阶段顺序或会话无效"
        );
        for sample in &stage.samples {
            Snapshot::parse(serde_json::to_value(&sample.snapshot)?)?;
            ensure!(sample.at_ms >= previous_ms, "播放证据采样顺序回退");
            previous_ms = sample.at_ms;
        }
    }
    let initial = &report.stages[0];
    let across = &report.stages[2];
    let backward = &report.stages[3];
    let paused = &report.stages[4];
    let resumed = &report.stages[5];
    for stage in [initial, across, backward, resumed] {
        let decoded = stage
            .samples
            .iter()
            .filter(|sample| sample.snapshot.decoded() && !sample.snapshot.paused)
            .collect::<Vec<_>>();
        let first = decoded.first().context("阶段没有真实视频解码证据")?;
        let last = decoded.last().context("阶段缺少后续视频帧")?;
        ensure!(
            last.at_ms > first.at_ms
                && last.snapshot.position > first.snapshot.position + 0.25
                && last.snapshot.presented_frames() >= first.snapshot.presented_frames() + 2,
            "真实视频时钟或非丢弃帧没有推进：{}",
            stage.name
        );
    }
    let first = &across.samples.first().context("缺少跨段前快照")?.snapshot;
    let last = &across.samples.last().context("缺少跨段后快照")?.snapshot;
    ensure!(
        first.position >= 31.6
            && first.position < SEGMENT_SECONDS
            && last.position > SEGMENT_SECONDS + 0.8,
        "真实时钟没有跨过 33042ms 分段边界"
    );
    for pair in across.samples.windows(2) {
        let delta = pair[1].snapshot.position - pair[0].snapshot.position;
        ensure!(
            pair[1].at_ms >= pair[0].at_ms
                && (-0.05..=2.0).contains(&delta)
                && pair[1].snapshot.total_video_frames >= pair[0].snapshot.total_video_frames
                && pair[1].snapshot.dropped_video_frames >= pair[0].snapshot.dropped_video_frames
                && pair[1].snapshot.presented_frames() >= pair[0].snapshot.presented_frames(),
            "跨段时钟回退、跳变或非丢弃帧计数重置"
        );
    }
    let second_segment = across
        .samples
        .iter()
        .filter(|sample| {
            sample.snapshot.decoded()
                && !sample.snapshot.paused
                && sample.snapshot.position > SEGMENT_SECONDS
        })
        .collect::<Vec<_>>();
    let first = second_segment.first().context("第二段缺少真实视频帧")?;
    let last_second = second_segment.last().context("第二段缺少后续视频帧")?;
    ensure!(
        last_second.at_ms > first.at_ms
            && last_second.snapshot.position > first.snapshot.position + 0.25
            && last_second.snapshot.presented_frames() >= first.snapshot.presented_frames() + 2,
        "第二段时钟或非丢弃视频帧没有独立推进"
    );
    let back = &backward.samples.last().context("缺少回跳快照")?.snapshot;
    ensure!(
        back.position >= 4.8 && back.position < 9.0 && back.position < last.position - 20.0,
        "向后 seek 没有回到第一段"
    );
    let paused_first = &paused.samples.first().context("缺少暂停前快照")?.snapshot;
    let paused_last = &paused.samples.last().context("缺少暂停后快照")?.snapshot;
    ensure!(
        paused.samples.len() >= 2
            && paused.samples.last().unwrap().at_ms - paused.samples.first().unwrap().at_ms >= 400
            && paused_first.decoded()
            && paused_first.paused
            && paused_last.paused
            && (paused_last.position - paused_first.position).abs() <= 0.2,
        "暂停后真实视频时钟仍在推进或观测时间不足"
    );
    let saved = number(&report.history["position"], -100.0);
    ensure!(
        (4.0..9.0).contains(&saved)
            && (saved - paused_first.position.floor()).abs() <= 1.0
            && report.history["siteKey"] == "rust-dash"
            && report.history["vodId"] == "43"
            && report.history["lineIndex"] == 0
            && report.history["epIndex"] == 0,
        "真实暂停位置没有保存为历史"
    );
    ensure!(
        report.destroyed_session == initial.session
            && report.stages[..5]
                .iter()
                .all(|stage| stage.session == initial.session)
            && resumed.session != initial.session,
        "销毁和重挂会话证据无效"
    );
    let restored = resumed
        .samples
        .iter()
        .find(|sample| sample.snapshot.decoded() && sample.snapshot.position >= saved - 0.2)
        .context("重挂后没有从真实历史续播")?;
    let first_decoded = resumed
        .samples
        .iter()
        .find(|sample| sample.snapshot.decoded())
        .context("重挂后没有真实视频帧")?;
    ensure!(
        restored.snapshot.position < saved + 3.0 && restored.at_ms - first_decoded.at_ms <= 1500,
        "重挂未及时恢复历史位置，不能把从零自然播放当作续播"
    );
    let origin = resumed.samples.first().context("重挂后没有初始快照")?;
    let elapsed = (restored.at_ms - origin.at_ms) as f64 / 1000.0;
    ensure!(
        origin.snapshot.position >= saved - 0.2
            || restored.snapshot.position - origin.snapshot.position > elapsed + 0.5,
        "重挂时钟只按自然速度推进，没有历史位置恢复证据"
    );
    if finished {
        let controls = &report.controls;
        let first_control = controls["samples"]
            .as_array()
            .and_then(|samples| samples.first())
            .context("控件验收缺少时序证据")?;
        ensure!(
            controls["previousSession"] == resumed.session
                && controls["session"] != initial.session
                && first_control["atMs"].as_u64().is_some_and(|at| at
                    >= resumed
                        .samples
                        .last()
                        .map_or(u64::MAX, |sample| sample.at_ms)),
            "控件验收不是本轮续播后的新会话"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_only_or_missing_quality_never_proves_decoding() {
        let clock_only =
            json!({"position":34.0,"duration":66.084,"paused":false,"capturing":false});
        assert!(Snapshot::parse(clock_only.clone()).is_err());
        let mut no_frames = clock_only;
        no_frames["videoWidth"] = json!(640);
        no_frames["videoHeight"] = json!(360);
        no_frames["readyState"] = json!(4);
        no_frames["totalVideoFrames"] = json!(0);
        no_frames["droppedVideoFrames"] = json!(0);
        assert!(!Snapshot::parse(no_frames.clone()).unwrap().decoded());
        no_frames["totalVideoFrames"] = json!(12);
        assert!(Snapshot::parse(no_frames.clone()).unwrap().decoded());
        no_frames["droppedVideoFrames"] = json!(12);
        assert!(!Snapshot::parse(no_frames.clone()).unwrap().decoded());
        no_frames["droppedVideoFrames"] = json!(13);
        assert!(Snapshot::parse(no_frames).is_err());
    }
    #[test]
    fn exit_ok_or_empty_stages_never_passes_parent_validation() {
        assert!(validate_report(&json!({"ok":true}), "nonce").is_err());
        let report = Report {
            version: 1,
            nonce: "nonce".into(),
            ok: true,
            error: None,
            stages: Vec::new(),
            destroyed_session: String::new(),
            history: Value::Null,
            controls: Value::Null,
            cleanup: true,
        };
        assert!(validate_report(&serde_json::to_value(report).unwrap(), "nonce").is_err());
    }
    pub(super) fn sample(at_ms: u64, position: f64, total: u64, paused: bool) -> Sample {
        Sample {
            at_ms,
            snapshot: Snapshot {
                position,
                duration: TOTAL_SECONDS,
                paused,
                capturing: false,
                video_width: 640,
                video_height: 360,
                ready_state: 4,
                total_video_frames: total,
                dropped_video_frames: 0,
            },
        }
    }
    fn report() -> Value {
        let stages = [
            (
                "initial",
                "first",
                vec![sample(0, 0.1, 4, false), sample(600, 0.7, 20, false)],
            ),
            (
                "beforeBoundary",
                "first",
                vec![sample(1000, 31.8, 30, false)],
            ),
            (
                "acrossBoundary",
                "first",
                vec![
                    sample(1000, 31.8, 30, false),
                    sample(1800, 32.6, 50, false),
                    sample(3200, 34.0, 90, false),
                    sample(3800, 34.6, 105, false),
                ],
            ),
            (
                "backwardSeek",
                "first",
                vec![sample(4000, 5.1, 100, false), sample(4600, 5.7, 115, false)],
            ),
            (
                "paused",
                "first",
                vec![sample(4700, 5.8, 116, true), sample(5200, 5.8, 116, true)],
            ),
            (
                "resumed",
                "second",
                vec![
                    sample(7000, 0.1, 4, false),
                    sample(7200, 5.1, 10, false),
                    sample(7800, 5.7, 28, false),
                ],
            ),
        ]
        .into_iter()
        .map(|(name, session, samples)| Stage {
            name: name.into(),
            session: session.into(),
            samples,
        })
        .collect();
        let mut controls = controls::tests::evidence();
        controls["previousSession"] = json!("second");
        serde_json::to_value(Report { version: 1, nonce: "nonce".into(), ok: true, error: None, stages, destroyed_session: "first".into(), history: json!({"siteKey":"rust-dash","vodId":"43","lineIndex":0,"epIndex":0,"position":5}), controls, cleanup:true }).unwrap()
    }
    #[test]
    fn unrelated_or_earlier_control_receipts_do_not_pass_the_parent() {
        let valid = report();
        for (path, bad) in [
            ("/controls/previousSession", json!("unrelated")),
            ("/controls/session", json!("first")),
            ("/controls/samples/0/atMs", json!(0)),
        ] {
            let mut broken = valid.clone();
            *broken.pointer_mut(path).unwrap() = bad;
            assert!(
                validate_report(&broken, "nonce").is_err(),
                "accepted unrelated control evidence {path}"
            );
        }
    }
    #[test]
    fn parent_accepts_measured_stages_but_rejects_wrong_nonce_or_dropped_only_progress() {
        let mut report = report();
        validate_report(&report, "nonce").unwrap();
        assert!(validate_report(&report, "different").is_err());
        report["stages"][0]["samples"][1]["snapshot"]["droppedVideoFrames"] = json!(16);
        assert!(validate_report(&report, "nonce").is_err());
    }
    #[test]
    fn natural_playback_to_saved_second_is_not_history_restore() {
        let mut report = report();
        report["stages"][5]["samples"] = serde_json::to_value(vec![
            sample(7000, 0.1, 4, false),
            sample(12000, 5.1, 120, false),
            sample(12600, 5.7, 140, false),
        ])
        .unwrap();
        assert!(validate_report(&report, "nonce").is_err());
        // Even if every earlier frame was dropped, natural clock motion is insufficient.
        report["stages"][5]["samples"][0]["snapshot"]["droppedVideoFrames"] = json!(4);
        assert!(validate_report(&report, "nonce").is_err());
    }
    #[test]
    fn second_segment_clock_cannot_hide_video_stalled_at_first_segment_end() {
        let mut report = report();
        report["stages"][2]["samples"] = serde_json::to_value(vec![
            sample(1000, 31.8, 30, false),
            sample(1800, 32.6, 50, false),
            sample(2300, 33.1, 50, false),
            sample(3200, 34.0, 50, false),
            sample(3800, 34.6, 50, false),
        ])
        .unwrap();
        assert!(validate_report(&report, "nonce").is_err());
    }
}
