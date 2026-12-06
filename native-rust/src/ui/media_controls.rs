use super::*;

pub(super) fn media_address_label(address: &str) -> String {
    let protocol = match address.trim_start().split_once(':') {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("rtmp") => "RTMP",
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("rtsp") => "RTSP",
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("udp") => "UDP",
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("rtp") => "RTP",
        _ => return address.to_owned(),
    };
    format!("{protocol} 直播（地址已隐藏）")
}

#[component]
pub(super) fn PlaybackStage(
    address: String,
    title: String,
    #[props(default = true)] autoplay: bool,
    #[props(default)] live: bool,
    #[props(default)] entry: Value,
    #[props(default)] subtitle: Option<crate::subtitle::SubtitleTrack>,
    onsession: EventHandler<String>,
    #[props(default)] onready: EventHandler<String>,
    #[props(default)] onretry: Option<EventHandler<()>>,
) -> Element {
    let ui = use_context::<Ui>();
    let live = live || crate::media::is_live_transport(&address);
    let mut session = use_signal(String::new);
    let mut generation = use_signal(|| 0u64);
    let last = ui.player_event.read().clone();
    let failure = if s(&last, "session") == *session.read() {
        playback_failure(&last)
    } else {
        String::new()
    };
    rsx! {
        div { class: "player-stage", role: "group", aria_label: "内置播放器：{title}",
            runtime::PlayerSurface {
                key: "{generation}", address: address.clone(), entry: entry.clone(), live, autoplay, subtitle: subtitle.clone(),
                class: "player-stage-inner",
                onsession: move |id: String| { session.set(id.clone()); onsession.call(id); },
                onready: move |id: String| {
                    if id.is_empty() || session.peek().as_str() == id.as_str() {
                        onready.call(id);
                    }
                },
            }
        }
        div { class: "player-bar",
            span { class: "field-hint", if live { "直播不写入观看历史" } else { "自动保存观看进度并续播" } }
            PlaybackOptions { key: "{session}", session: session.read().clone() }
        }
        if !failure.is_empty() {
            div { class: "banner banner-danger", "{failure}"
                button { class: "btn btn-sm", onclick: move |_| {
                    if let Some(onretry) = onretry { onretry.call(()); }
                    else { generation += 1; }
                }, "重试播放" }
            }
        }
        MediaDiagnostics { address }
    }
}

fn track_label(track: &crate::player_contract::MediaTrack, index: usize) -> String {
    if !track.label.trim().is_empty() {
        track.label.clone()
    } else if !track.language.trim().is_empty() {
        track.language.clone()
    } else {
        format!("轨道 {}", index + 1)
    }
}

fn track_id(value: &str, kind: crate::player_contract::TrackKind) -> Result<Option<u64>> {
    if kind == crate::player_contract::TrackKind::Subtitle && value == "off" {
        return Ok(None);
    }
    let id = value.parse::<u64>()?;
    anyhow::ensure!(
        id > 0 && id <= 9_007_199_254_740_991 && id.to_string() == value,
        "轨道标识无效"
    );
    Ok(Some(id))
}

async fn choose_track(
    mut ui: Ui,
    session: &str,
    revision: u64,
    kind: crate::player_contract::TrackKind,
    value: &str,
) -> Result<()> {
    let id = track_id(value, kind)?;
    let tracks = ui
        .backend()
        .select_track(session, revision, kind, id)
        .await?;
    ui.playback_controls.write().accept_tracks(session, tracks);
    Ok(())
}

async fn choose_super_resolution(mut ui: Ui, session: &str, value: &str) -> Result<()> {
    let mode = serde_json::from_value::<crate::sr_policy::Mode>(json!(value))?;
    let (plan, settings) = ui.backend().select_super_resolution(session, mode).await?;
    if ui.backend().active_session().as_deref() == Some(session) {
        ui.settings.set(settings);
        ui.playback_controls.write().confirm_sr(session, plan);
    }
    Ok(())
}

#[component]
fn PlaybackOptions(session: String) -> Element {
    use crate::{
        player_contract::TrackKind,
        sr_policy::{Mode, Tier},
    };
    let ui = use_context::<Ui>();
    let mut busy = use_signal(|| false);
    let mut refresh = use_signal(|| 0u64);
    let controls = ui.playback_controls.read().clone();
    let current = !session.is_empty() && controls.session == session;
    let tracks = if current {
        controls.tracks
    } else {
        Default::default()
    };
    let audio = tracks
        .audio
        .iter()
        .find(|track| track.active)
        .map(|track| track.id.to_string())
        .unwrap_or_default();
    let subtitle = tracks
        .subtitles
        .iter()
        .find(|track| track.active)
        .map(|track| track.id.to_string())
        .unwrap_or_else(|| "off".into());
    let decision = controls.super_resolution.filter(|_| current);
    let mode = decision
        .as_ref()
        .map(|plan| plan.mode)
        .unwrap_or_else(|| Mode::parse(&s(&ui.settings.read(), "superResolution")));
    let mode_value = match mode {
        Mode::Auto => "auto",
        Mode::Off => "off",
        Mode::Low => "low",
        Mode::Balanced => "balanced",
        Mode::High => "high",
    };
    let status = match decision.as_ref() {
        Some(plan) if plan.reason == "awaiting-context" => "等待视频测量",
        Some(plan) => match plan.tier {
            Tier::Off => "原画",
            Tier::Low => "轻量放大",
            Tier::Balanced => "FSR 均衡",
            Tier::High => "FSR 高画质",
        },
        None => "等待播放器就绪",
    };
    let revision = tracks.revision;
    let audio_session = session.clone();
    let subtitle_session = session.clone();
    rsx! { div { class: "hstack", role: "group", aria_label: "播放选项",
        if !tracks.audio.is_empty() {
            label { "音轨"
                select { key: "audio-{revision}-{refresh}", class: "input", aria_label: "音轨", value: audio.clone(), disabled: !current || busy(),
                    onchange: move |event| {
                        if busy() { return; }
                        busy.set(true);
                        let session = audio_session.clone(); let value = event.value();
                        spawn(async move { ui.report(choose_track(ui, &session, revision, TrackKind::Audio, &value).await); busy.set(false); refresh += 1; });
                    },
                    if audio.is_empty() { option { value: "", disabled: true, "等待轨道确认" } }
                    for (index, track) in tracks.audio.iter().enumerate() { option { value: "{track.id}", {track_label(track, index)} } }
                }
            }
        }
        if !tracks.subtitles.is_empty() {
            label { "字幕"
                select { key: "subtitle-{revision}-{refresh}", class: "input", aria_label: "字幕", value: subtitle, disabled: !current || busy(),
                    onchange: move |event| {
                        if busy() { return; }
                        busy.set(true);
                        let session = subtitle_session.clone(); let value = event.value();
                        spawn(async move { ui.report(choose_track(ui, &session, revision, TrackKind::Subtitle, &value).await); busy.set(false); refresh += 1; });
                    },
                    option { value: "off", "关闭" }
                    for (index, track) in tracks.subtitles.iter().enumerate() { option { value: "{track.id}", {track_label(track, index)} } }
                }
            }
        }
        label { "实时超分"
            select { key: "sr-{refresh}", class: "input", aria_label: "实时超分", value: mode_value, disabled: !current || busy(),
                onchange: move |event| {
                    if busy() { return; }
                    busy.set(true);
                    let session = session.clone(); let value = event.value();
                    spawn(async move { ui.report(choose_super_resolution(ui, &session, &value).await); busy.set(false); refresh += 1; });
                },
                option { value: "auto", "自动（推荐）" }
                option { value: "off", "关闭，保持原画" }
                option { value: "low", "轻量放大" }
                option { value: "balanced", "FSR 均衡" }
                option { value: "high", "FSR 高画质" }
            }
        }
        span { class: "field-hint", "{status}" }
    } }
}

fn playback_failure(event: &Value) -> String {
    match s(event, "event").as_str() {
        "error" => {
            let label = match s(event, "errorCategory").as_str() {
                "network" => "媒体网络请求失败",
                "decode" => "当前环境无法解码此音视频编码",
                "drm" => "此片源需要内容授权",
                "format" => "媒体格式或清单无效",
                "capability" => "当前环境缺少此播放能力",
                _ => "视频加载失败",
            };
            let detail = s(event, "error");
            if detail.is_empty() {
                label.into()
            } else {
                format!("{label}：{detail}")
            }
        }
        "hlsError" if event["fatal"] == true && event["recovered"] != true => {
            match s(event, "errorType").as_str() {
                "networkError" => "HLS 网络请求失败，请重试或换线".into(),
                "mediaError" => "HLS 解码失败，请重试或换线".into(),
                _ => "HLS 加载失败，请查看媒体诊断或换线".into(),
            }
        }
        _ => String::new(),
    }
}

#[component]
fn MediaDiagnostics(address: String) -> Element {
    let ui = use_context::<Ui>();
    let mut result = use_signal(|| Value::Null);
    let mut busy = use_signal(|| false);
    let cancel = use_hook(move || ui.backend().shutdown.child_token());
    let cleanup = cancel.clone();
    use_drop(move || cleanup.cancel());
    let report = result.read().clone();
    let format = s(&report, "container");
    let evidence = array(&report["evidence"])
        .iter()
        .map(|item| {
            let source = match s(item, "source").as_str() {
                "signature" => "内容特征",
                "mime" => "响应类型",
                "url" => "地址后缀",
                _ => "未知",
            };
            format!("{source}：{}", s(item, "value"))
        })
        .collect::<Vec<_>>()
        .join(" · ");
    let sampling = format!(
        "{:.0} ms · 采样 {:.0} 字节",
        number(&report["ms"], 0.0),
        number(&report["sample"]["bytes"], 0.0)
    );
    let error = format!(
        "{}：{}",
        diagnostic_label(&s(&report, "errorCategory")),
        s(&report, "error")
    );
    rsx! { div { class: "panel panel-body-pad",
        div { class: "hstack",
            button { class: "btn btn-sm", disabled: *busy.read() || address.is_empty(), onclick: move |_| {
                busy.set(true);
                let address = address.clone(); let cancel = cancel.clone();
                spawn(async move {
                    let probe = ui.backend().media.inspect(&address, &cancel).await;
                    if cancel.is_cancelled() { return; }
                    if let Some(value) = ui.report(probe) { result.set(value); }
                    busy.set(false);
                });
            }, if *busy.read() { span { class: "spin" } "正在诊断…" } else { "媒体诊断" } }
            span { class: "field-hint", "检查格式与连通性，解码能力以实际播放为准" }
        }
        if !report.is_null() {
            div { class: "hstack",
                span { class: "tag tag-outline", if format.is_empty() { "未识别格式" } else { "{format}" } }
                if let Some(status) = report["http"]["status"].as_u64() { span { class: "text-3 fs-12", "HTTP {status}" } }
                span { class: "text-3 fs-12", "{sampling}" }
            }
            if !evidence.is_empty() { div { class: "field-hint", "{evidence}" } }
            if !s(&report["http"], "contentType").is_empty() { div { class: "field-hint mono", {s(&report["http"], "contentType")} } }
            if report["ok"] != true { div { class: "banner banner-danger", "{error}" } }
        }
    } }
}

fn diagnostic_label(category: &str) -> &'static str {
    match category {
        "http_status" => "服务器拒绝请求",
        "non_media" => "响应为网页或错误内容",
        "unknown_media" => "暂未识别媒体类型",
        "network" => "网络请求失败",
        "timeout" => "探测超时",
        "cancelled" => "探测已取消",
        "unsupported_protocol" => "内置播放器不支持此协议",
        "invalid_address" => "播放地址无效",
        _ => "诊断失败",
    }
}

#[cfg(test)]
mod builtin_playback_tests {
    use super::*;
    use crate::ui::test_support;
    use dioxus::core::{DynamicNode, ElementId, TemplateAttribute, TemplateNode};

    fn select_target(dom: &VirtualDom, label: &str) -> ElementId {
        fn template_target(
            template: &TemplateNode,
            node: &VNode,
            dom: &VirtualDom,
            label: &str,
        ) -> Option<ElementId> {
            let TemplateNode::Element {
                tag,
                attrs,
                children,
                ..
            } = template
            else {
                return None;
            };
            if *tag == "select" && attrs.iter().any(|attr| matches!(attr, TemplateAttribute::Static { name: "aria-label", value, .. } if *value == label)) {
                return attrs.iter().find_map(|attr| match attr {
                    TemplateAttribute::Dynamic { id } => node.mounted_dynamic_attribute(*id, dom),
                    _ => None,
                });
            }
            children
                .iter()
                .find_map(|child| template_target(child, node, dom, label))
        }
        fn visit(node: &VNode, dom: &VirtualDom, label: &str, targets: &mut Vec<ElementId>) {
            for root in node.template.roots {
                if let Some(id) = template_target(root, node, dom, label) {
                    targets.push(id);
                }
            }
            for (index, child) in node.dynamic_nodes.iter().enumerate() {
                match child {
                    DynamicNode::Fragment(nodes) => {
                        for child in nodes {
                            visit(child, dom, label, targets);
                        }
                    }
                    DynamicNode::Component(component) => {
                        if let Some(scope) = component.mounted_scope(index, node, dom) {
                            visit(scope.root_node(), dom, label, targets);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut targets = Vec::new();
        visit(dom.base_scope().root_node(), dom, label, &mut targets);
        assert_eq!(
            targets.len(),
            1,
            "选择框应有唯一挂载目标：{label}；{targets:?}"
        );
        targets[0]
    }

    fn options_harness() -> Element {
        let mut ui = test_support::provide_ui();
        use_hook(move || {
            ui.playback_controls.set(runtime::PlaybackControls {
                session: "current".into(),
                tracks: serde_json::from_value(json!({"revision":2,"audio":[{"id":8,"label":"English <b>","language":"en","active":true}],"subtitles":[{"id":5,"label":"","language":"zh","active":false}]})).unwrap(),
                super_resolution: Some(crate::sr_policy::Policy::new(crate::sr_policy::Mode::Auto).snapshot()),
            });
        });
        rsx! {PlaybackOptions {session:"current"}}
    }

    #[tokio::test]
    async fn playback_menus_are_rendered_by_dioxus_with_track_labels_and_confirmed_mode() {
        let (_folder, dom, _) = test_support::build(options_harness);
        let view = test_support::rendered(&dom);
        for label in [
            "音轨",
            "字幕",
            "English <b>",
            "zh",
            "实时超分",
            "自动（推荐）",
            "等待视频测量",
        ] {
            assert!(
                view.text.contains(label),
                "缺少 Rust 控件：{label}；{}",
                view.text
            );
        }
        assert!(!view.attributes.contains("dangerous_inner_html"));
    }

    #[tokio::test]
    async fn rejected_playback_menu_change_keeps_the_confirmed_selection_and_settings() {
        use dioxus::html::{PlatformEventData, SerializedFormData};
        use std::{any::Any, time::Duration};
        let (_folder, mut dom, ui, _) =
            test_support::build_with_services(options_harness, |_| {}, |_| {});
        let before = ui.backend().store.settings().unwrap();
        let tracks = ui.playback_controls.peek().tracks.clone();
        let id = select_target(&dom, "实时超分");
        dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
        let event = Event::new(
            Rc::new(PlatformEventData::new(Box::new(SerializedFormData::new(
                "untrusted-mode".into(),
                vec![],
            )))) as Rc<dyn Any>,
            true,
        );
        dom.runtime().handle_event("change", event, id);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                dom.render_immediate_to_vec();
                if !ui.toasts.peek().is_empty() {
                    break;
                }
                dom.wait_for_work().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(ui.backend().store.settings().unwrap(), before);
        assert_eq!(ui.playback_controls.peek().tracks, tracks);
        assert_eq!(
            ui.playback_controls
                .peek()
                .super_resolution
                .as_ref()
                .unwrap()
                .mode,
            crate::sr_policy::Mode::Auto
        );
        assert!(
            ui.toasts
                .peek()
                .iter()
                .any(|toast| s(toast, "text").contains("unknown variant")),
            "toasts={:?}",
            ui.toasts.peek()
        );
    }

    #[test]
    fn playback_track_choices_parse_strict_ids_and_plain_text_fallback_labels() {
        use crate::player_contract::{MediaTrack, TrackKind};
        assert_eq!(track_id("off", TrackKind::Subtitle).unwrap(), None);
        assert_eq!(track_id("8", TrackKind::Audio).unwrap(), Some(8));
        for invalid in ["off", "0", "-1", "+1", "01", "1;script", "9007199254740992"] {
            assert!(track_id(invalid, TrackKind::Audio).is_err());
        }
        let mut track = MediaTrack {
            id: 1,
            label: String::new(),
            language: String::new(),
            active: false,
        };
        assert_eq!(track_label(&track, 1), "轨道 2");
        track.language = "en".into();
        assert_eq!(track_label(&track, 1), "en");
        track.label = "<script>".into();
        assert_eq!(track_label(&track, 1), "<script>");
    }

    #[test]
    fn transport_address_labels_hide_details_and_preserve_other_addresses() {
        for (address, expected) in [
            (
                "rtmp://private-host/live/private-path?token=private-key",
                "RTMP 直播（地址已隐藏）",
            ),
            (
                "rtsp://private-user:private-password@private-host/private-path",
                "RTSP 直播（地址已隐藏）",
            ),
            ("udp://@239.123.45.67:5004", "UDP 直播（地址已隐藏）"),
            ("rtp://@:54321", "RTP 直播（地址已隐藏）"),
            (
                " \tRtSp://private-host/private-path\n",
                "RTSP 直播（地址已隐藏）",
            ),
        ] {
            assert_eq!(media_address_label(address), expected);
        }
        for address in [
            "",
            "https://media.invalid/public.m3u8?token=public",
            "spider://source/entry",
        ] {
            assert_eq!(media_address_label(address), address);
        }
    }

    fn harness() -> Element {
        test_support::provide_ui();
        rsx! {PlaybackStage {
            address: "https://media.invalid/episode.m3u8",
            title: "内置播放测试",
            entry: json!({"siteKey":"fixture","vodId":"one","lineIndex":0,"epIndex":0}),
            onsession: |_| {},
        }}
    }

    #[tokio::test]
    async fn stage_renders_builtin_surface_and_progress_without_external_player_entry() {
        let (_folder, dom, _) = test_support::build(harness);
        let view = test_support::rendered(&dom);
        assert!(
            view.components
                .iter()
                .any(|name| name.ends_with("PlayerSurface"))
        );
        assert!(!view.text.contains("外部播放器"), "{}", view.text);
        assert!(!view.text.contains("mpv"), "{}", view.text);
        assert!(view.text.contains("自动保存观看进度"));
    }
}
