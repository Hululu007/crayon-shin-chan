use super::*;
use crate::{
    ai,
    capture_contract::{
        CaptureCommand, CaptureEnvelope, CaptureLimits, CaptureMetadata, CaptureReply,
        CaptureResult, CaptureTransaction, FrameBudget, MAX_FRAMES,
    },
};
use tokio::time::{Duration, timeout};

#[derive(Clone, Copy)]
struct SummaryState {
    phase: Signal<&'static str>,
    visual: Signal<bool>,
    result: Signal<Value>,
    error: Signal<String>,
    progress: Signal<Value>,
    frames: Signal<usize>,
    cancel: Signal<CancellationToken>,
}

fn run(mut state: SummaryState, ui: Ui, input: Value, visual: bool) {
    if *state.phase.peek() != "idle" {
        return;
    }
    let cancel = CancellationToken::new();
    state.cancel.set(cancel.clone());
    state.visual.set(visual);
    state.result.set(Value::Null);
    state.error.set(String::new());
    state.frames.set(0);
    state
        .phase
        .set(if visual { "capture" } else { "summarize" });
    spawn(async move {
        let outcome = async {
            let frames = if visual {
                capture(state, ui, &cancel).await?
            } else {
                Vec::new()
            };
            if cancel.is_cancelled() {
                anyhow::bail!("已停止");
            }
            state.frames.set(frames.len());
            state.phase.set("summarize");
            let svc = ui.backend();
            ai::summarize(&svc.store, &svc.sources.net, &input, frames, &cancel).await
        }
        .await;
        match outcome {
            Ok(value) => state.result.set(value),
            Err(error) if !cancel.is_cancelled() => state.error.set(format!("{error:#}")),
            Err(_) => {}
        }
        state.progress.set(Value::Null);
        state.phase.set("idle");
    });
}

struct Restore {
    transaction: CaptureTransaction,
    armed: bool,
}

async fn capture_command(command: &CaptureEnvelope, wait: Duration) -> Result<CaptureResult> {
    let mut bridge = document::eval(CAPTURE_BRIDGE);
    bridge.send(command)?;
    let reply = timeout(wait, bridge.recv::<CaptureReply>())
        .await
        .map_err(|_| anyhow::anyhow!("抽帧播放桥响应超时"))??;
    command.validate_reply(reply)
}

impl Restore {
    async fn command(&mut self, command: CaptureCommand, wait: Duration) -> Result<CaptureResult> {
        let command = self.transaction.command(command)?;
        if matches!(command.command, CaptureCommand::BeginCapture { .. }) {
            self.armed = true;
        }
        capture_command(&command, wait).await
    }

    async fn finish(&mut self, metadata: Option<CaptureMetadata>) -> Result<()> {
        if !self.armed {
            return Ok(());
        }
        let result = self
            .command(CaptureCommand::RestoreCapture, Duration::from_secs(6))
            .await?;
        let CaptureResult::Restored(restored) = result else {
            anyhow::bail!("抽帧播放桥未确认恢复");
        };
        if let Some(metadata) = metadata {
            metadata.validate_restored(&restored)?;
        }
        self.armed = false;
        Ok(())
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(command) = self.transaction.command(CaptureCommand::RestoreCapture) else {
            return;
        };
        // Component removal cancels its task; restoration must survive that scope.
        dioxus::core::spawn_forever(async move {
            if let Err(error) = capture_command(&command, Duration::from_secs(6)).await {
                eprintln!("[capture] 抽帧退出恢复失败，保持历史保护：{error:#}");
            }
        });
    }
}

async fn capture(
    mut state: SummaryState,
    ui: Ui,
    cancel: &CancellationToken,
) -> Result<Vec<Value>> {
    let session = ui
        .backend()
        .active_session()
        .ok_or_else(|| anyhow::anyhow!("播放器还没准备好，请等画面出来再抽帧"))?;
    let mut restore = Restore {
        transaction: CaptureTransaction::new(&session)?,
        armed: false,
    };
    let mut metadata = None;
    let outcome = timeout(Duration::from_secs(600), async {
        let begun = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("已停止"),
            result = restore.command(CaptureCommand::BeginCapture { limits: CaptureLimits::default() }, Duration::from_secs(5)) => result?,
        };
        let CaptureResult::Begun(video) = begun else { anyhow::bail!("抽帧播放桥没有返回视频时长") };
        metadata = Some(video);
        let targets = ai::plan_frames(video.duration);
        anyhow::ensure!(!targets.is_empty() && targets.len() <= MAX_FRAMES, "这个视频没有可抽取的时间点");
        let total = targets.len();
        let mut budget = FrameBudget::new(video.duration)?;
        let mut frames = Vec::with_capacity(targets.len());
        for (i, at) in targets.into_iter().enumerate() {
            anyhow::ensure!(ui.backend().active_session().as_deref() == Some(session.as_str()), "播放页面已切换，抽帧已停止");
            state.progress.set(json!({"done":i,"total":total,"at":at}));
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => anyhow::bail!("已停止"),
                result = restore.command(CaptureCommand::CaptureFrame { position: at }, Duration::from_secs(18)) => result?,
            };
            let CaptureResult::Frame(frame) = result else { anyhow::bail!("抽帧播放桥没有返回图像") };
            frames.push(budget.accept(frame, at)?);
        }
        Ok(frames)
    }).await.unwrap_or_else(|_| Err(anyhow::anyhow!("抽帧超过 10 分钟，已停止并恢复播放")));
    if let Err(error) = restore.finish(metadata).await {
        ui.notify(
            format!(
                "抽帧已停止，恢复播放失败：{error:#}。播放进度仍受保护，请重试或重新打开该剧集。"
            ),
            "warn",
        );
        return Err(error);
    }
    outcome
}

#[component]
pub(in crate::ui) fn AiSummary(input: Value) -> Element {
    let ui = use_context::<Ui>();
    let mut state = SummaryState {
        phase: use_signal(|| "idle"),
        visual: use_signal(|| true),
        result: use_signal(|| Value::Null),
        error: use_signal(String::new),
        progress: use_signal(|| Value::Null),
        frames: use_signal(|| 0),
        cancel: use_signal(CancellationToken::new),
    };
    use_drop(move || state.cancel.peek().cancel());
    let text_input = input.clone();
    let visual_input = input.clone();
    let again = input.clone();
    let busy = *state.phase.read() != "idle";
    let result = state.result.read().clone();
    let has_key = !s(&ui.settings.read()["ai"], "apiKey").is_empty();
    let progress = state.progress.read().clone();
    let pct = if number(&progress["total"], 0.0) > 0.0 {
        (number(&progress["done"], 0.0) / number(&progress["total"], 1.0) * 100.0).round()
    } else {
        0.0
    };
    let copied = s(&result, "text");
    rsx! {div{class:"ai-block",
        div{class:"ai-head",div{class:"ai-head-text",div{class:"ai-title",Icon{name:"sparkle",size:14}"AI 剧情总结"}div{class:"ai-sub text-3 fs-12",{s(&input,"epName")}" · 让 AI 看一遍这一集，点了才开始"}}
            div{class:"hstack",
                if !result.is_null(){
                    button{class:"btn btn-sm",onclick:move |_|{let value=copied.clone();spawn(async move{copy(ui,&value).await;});},Icon{name:"link",size:12}"复制"}
                    button{class:"btn btn-sm",disabled:busy,onclick:move |_|run(state,ui,again.clone(),true),Icon{name:"refresh",size:12}"重新看一遍"}
                    button{class:"btn btn-sm",onclick:move |_|{state.cancel.peek().cancel();state.result.set(Value::Null);state.error.set(String::new());},Icon{name:"close",size:12}"收起"}
                }else{
                    button{class:"btn btn-sm",disabled:busy||!has_key,onclick:move |_|run(state,ui,text_input.clone(),false),"只看资料"}
                    button{class:"btn btn-primary btn-sm",disabled:busy||!has_key,onclick:move |_|run(state,ui,visual_input.clone(),true),if busy{span{class:"spin"}}else{Icon{name:"sparkle",size:13}}match *state.phase.read(){"capture"=>"正在抽帧…","summarize"=>"正在看片…",_=>"看一遍再总结"}}
                }
            }
        }
        if !has_key{div{class:"ai-body ai-hint","还没有配置 DeepSeek API Key，" a{href:"#",onclick:move |e|{e.prevent_default();ui.go(Page::Settings);},"去「设置 → AI 总结」"}"填一下就能用了。"}}
        if result.is_null()&&!busy&&has_key{div{class:"ai-body ai-hint","点「看一遍再总结」会先把这一集快速过一遍，每 20 秒抓一张画面（最多 120 张），再交给配置的 AI 服务。" br{}"抓画面会把整集缓冲一遍；画面没有声音，带硬字幕的片可以读字幕。"}}
        if *state.phase.read()=="capture"{div{class:"ai-body",div{class:"ai-hint",span{class:"spin"}"正在抽帧 "{s(&progress,"done")}" / "{s(&progress,"total")}" · "{clock(number(&progress["at"],0.0))}" · {pct}%"}div{class:"ai-bar",div{class:"ai-bar-fill",style:"width:{pct}%"}}div{class:"ai-foot text-3 fs-12","抽帧是把整集拉一遍" button{class:"btn btn-sm",onclick:move |_|state.cancel.peek().cancel(),"停止"}}}}
        if *state.phase.read()=="summarize"&&result.is_null(){div{class:"ai-body ai-hint",span{class:"spin"}if *state.visual.read(){"正在让 AI 看这 {state.frames} 张画面并写剧情…"}else{"正在让 AI 写这一集的剧情…"}button{class:"btn btn-sm",onclick:move |_|state.cancel.peek().cancel(),"停止"}}}
        if !state.error.read().is_empty(){div{class:"ai-body",div{class:"banner banner-danger","{state.error}"}}}
        if !result.is_null(){div{class:"ai-body ai-text",{s(&result,"text")}}div{class:"ai-foot text-3 fs-12",{s(&result,"model")}" · 耗时 "{format!("{:.1}s",number(&result["ms"],0.0)/1000.0)}if result["usage"].is_object(){" · "{s(&result["usage"],"total")}"tokens"}if *state.visual.read(){" · 看了 {state.frames} 张画面"}else{" · 只看资料"}" · " span{class:"ai-warn","AI 生成，可能不准，仅供参考"}}}
    }}
}

const CAPTURE_BRIDGE: &str = include_str!("../player_capture.js");
