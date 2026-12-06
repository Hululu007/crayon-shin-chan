use super::*;
use crate::{
    player_contract::{TrackKind, TrackSnapshot},
    sr_policy::Mode,
};

pub(super) async fn run(
    ui: Ui,
    mut mount: Signal<Option<Mount>>,
    mut ready: Signal<String>,
    clock: Instant,
    flv_session: &str,
) -> Result<Value> {
    let mut modes = Vec::new();
    for mode in [Mode::Off, Mode::Auto] {
        let (plan, settings) = ui
            .backend()
            .select_super_resolution(flv_session, mode)
            .await?;
        let persisted = ui.backend().store.settings()?;
        ensure!(
            plan.mode == mode
                && settings["superResolution"] == serde_json::to_value(mode)?
                && persisted["superResolution"] == settings["superResolution"],
            "真实超分回执与Rust持久化设置不一致"
        );
        modes.push(json!({"mode":mode,"applied":plan.mode,"saved":persisted["superResolution"]}));
    }
    ui.backend().command(flv_session, Command::Destroy).await?;
    mount.set(None);
    ready.set(String::new());
    sleep(Duration::from_millis(150)).await;
    let svc = ui.backend();
    let result = svc
        .media
        .resolve(
            &crate::spider::make_url("rust-dash", "B站", "42+100+32+360P"),
            &json!({"siteKey":"rust-dash"}),
            &svc.shutdown,
        )
        .await?;
    let address = s(&result, "url");
    ensure!(
        result["ok"] == true && address.starts_with("https://crayon-inline.invalid/dash/"),
        "真实DASH验收没有通过Rust生成清单"
    );
    mount.set(Some(Mount {
        generation: 3,
        address,
        kind: "dash".into(),
        entry: Value::Null,
    }));
    let session = wait_ready(ui, ready).await?;
    ensure!(session != flv_session, "DASH没有建立新播放会话");
    let (before, selected, after) = timeout(Duration::from_secs(15), async {
        loop {
            player_error(ui)?;
            let controls = ui.playback_controls.peek().clone();
            if controls.session == session && controls.tracks.audio.iter().any(|track| track.active)
            {
                controls.tracks.validate()?;
                let selected = controls
                    .tracks
                    .audio
                    .iter()
                    .find(|track| track.active)
                    .context("DASH缺少活动音轨")?
                    .id;
                match svc
                    .select_track(
                        &session,
                        controls.tracks.revision,
                        TrackKind::Audio,
                        Some(selected),
                    )
                    .await
                {
                    Ok(after) => return Ok::<_, anyhow::Error>((controls.tracks, selected, after)),
                    Err(error) if stale(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("真实Shaka未报告可选择的当前音轨")??;
    let stale_rejected = svc
        .select_track(&session, before.revision, TrackKind::Audio, Some(selected))
        .await
        .is_err_and(|error| stale(&error));
    let mut samples = collect(ui, &session, clock, 25, dash_decoded).await?;
    let first = samples.last().context("DASH没有视频快照")?.snapshot.clone();
    samples.extend(
        collect(ui, &session, clock, 10, |next| {
            dash_decoded(next)
                && next.position > first.position + 0.4
                && next.presented_frames() >= first.presented_frames() + 3
        })
        .await?,
    );
    let evidence = json!({"session":session,"previousSession":flv_session,"superResolution":modes,
        "tracksBefore":before,"tracksAfter":after,"selectedAudio":selected,
        "staleRevisionRejected":stale_rejected,"samples":samples});
    validate(&evidence)?;
    Ok(evidence)
}

fn stale(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}");
    message.contains("轨道快照已过期") || message.contains("轨道选择已过期或不存在")
}

fn dash_decoded(snapshot: &Snapshot) -> bool {
    snapshot.video_width > 0
        && snapshot.video_height > 0
        && snapshot.ready_state >= 2
        && snapshot.presented_frames() > 0
        && !snapshot.capturing
        && !snapshot.paused
        && (snapshot.duration - 60.0).abs() < 2.0
}

pub(super) fn validate(value: &Value) -> Result<()> {
    let session = s(value, "session");
    let previous = s(value, "previousSession");
    ensure!(
        !session.is_empty() && !previous.is_empty() && session != previous,
        "真实控件验收会话无效"
    );
    let modes = value["superResolution"]
        .as_array()
        .context("缺少真实超分设置回执")?;
    ensure!(modes.len() == 2, "超分设置回执数量无效");
    for (row, mode) in modes.iter().zip(["off", "auto"]) {
        ensure!(
            row["mode"] == mode && row["applied"] == mode && row["saved"] == mode,
            "超分设置未得到真实执行和持久化确认"
        );
    }
    let before: TrackSnapshot = serde_json::from_value(value["tracksBefore"].clone())?;
    let after: TrackSnapshot = serde_json::from_value(value["tracksAfter"].clone())?;
    before.validate()?;
    after.validate()?;
    let selected = value["selectedAudio"].as_u64().context("缺少已选择音轨")?;
    ensure!(
        after.revision > before.revision
            && value["staleRevisionRejected"] == true
            && before.audio.iter().any(|track| track.id == selected)
            && after
                .audio
                .iter()
                .any(|track| track.id == selected && track.active),
        "真实轨道回执或过期快照拒绝未通过"
    );
    let samples: Vec<Sample> = serde_json::from_value(value["samples"].clone())?;
    let decoded = samples
        .iter()
        .filter(|sample| dash_decoded(&sample.snapshot))
        .collect::<Vec<_>>();
    let first = decoded.first().context("DASH没有真实视频帧")?;
    let last = decoded.last().context("DASH没有后续视频帧")?;
    for sample in &samples {
        Snapshot::parse(serde_json::to_value(&sample.snapshot)?)?;
    }
    ensure!(
        last.at_ms > first.at_ms
            && last.snapshot.position > first.snapshot.position + 0.25
            && last.snapshot.presented_frames() >= first.snapshot.presented_frames() + 2,
        "DASH轨道命令后视频时钟或非丢弃帧没有推进"
    );
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    pub(in super::super) fn evidence() -> Value {
        let mut first = super::super::tests::sample(8000, 0.5, 10, false);
        let mut last = super::super::tests::sample(8600, 1.1, 25, false);
        first.snapshot.duration = 60.0;
        last.snapshot.duration = 60.0;
        json!({"session":"dash","previousSession":"flv","superResolution":[
            {"mode":"off","applied":"off","saved":"off"},{"mode":"auto","applied":"auto","saved":"auto"}],
            "tracksBefore":{"revision":1,"audio":[{"id":1,"label":"English","language":"en","active":true}],"subtitles":[]},
            "tracksAfter":{"revision":2,"audio":[{"id":1,"label":"English","language":"en","active":true}],"subtitles":[]},
            "selectedAudio":1,"staleRevisionRejected":true,"samples":[first,last]})
    }
    #[test]
    fn control_receipts_require_persistence_revision_and_real_frame_progress() {
        let valid = evidence();
        validate(&valid).unwrap();
        for (path, bad) in [
            ("/superResolution/0/saved", json!("auto")),
            ("/tracksAfter/revision", json!(1)),
            ("/staleRevisionRejected", json!(false)),
            ("/samples/1/snapshot/totalVideoFrames", json!(10)),
        ] {
            let mut broken = valid.clone();
            *broken.pointer_mut(path).unwrap() = bad;
            assert!(
                validate(&broken).is_err(),
                "accepted invalid control receipt {path}"
            );
        }
    }
}
