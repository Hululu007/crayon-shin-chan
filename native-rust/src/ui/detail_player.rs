use super::*;
use crate::{danmaku_timeline::DanmakuOptions, dedupe, media};
mod ai_summary;
#[cfg(test)]
mod file_selection_tests;
use ai_summary::AiSummary;
use tokio_util::sync::CancellationToken;

fn sources_for(ui: Ui, detail: &Value) -> Vec<Value> {
    let mut out = vec![detail.clone()];
    let filter_commentary = flag(&ui.settings.read()["filterCommentary"], true);
    let results = ui.results.read();
    let browse_results = ui.browse_results.read();
    let merged = dedupe::merge_results_iter(
        results.iter().chain(browse_results.iter()),
        "",
        filter_commentary,
        None,
    );
    for vod in array(&merged["merged"]) {
        let mut group = vec![vod.clone()];
        group.extend(array(&vod["alternatives"]));
        if group
            .iter()
            .any(|v| v["siteKey"] == detail["siteKey"] && v["vod_id"] == detail["vod_id"])
        {
            for item in group {
                if !out
                    .iter()
                    .any(|v| v["siteKey"] == item["siteKey"] && v["vod_id"] == item["vod_id"])
                {
                    out.push(item);
                }
            }
            break;
        }
    }
    out
}

#[cfg(test)]
mod sources_for_benchmark_tests {
    use super::*;
    use crate::ui::test_support;
    use std::{hint::black_box, time::Instant};

    const WARMUP_CALLS: usize = 12;
    const CALLS_PER_SAMPLE: usize = 40;
    const SAMPLES: usize = 35;

    fn harness() -> Element {
        test_support::provide_ui();
        rsx! { div {} }
    }

    fn vod(site_index: usize, item_index: usize) -> Value {
        let site_key = format!("site-{site_index:02}");
        let is_target = item_index == 0;
        let mut item = json!({
            "siteKey":site_key,
            "vod_id":if is_target { format!("site-{site_index:02}-target") } else { format!("site-{site_index:02}-{item_index:04}") },
            "vod_name":if is_target { "固定基准目标".to_owned() } else { format!("独立作品 {site_index:02}-{item_index:04}") },
            "type_name":"电视剧",
            "vod_year":"",
            "vod_pic":"",
            "vod_remarks":"",
            "vod_score":0
        });
        if is_target {
            item["vod_pic"] = json!(format!("poster-{site_index}"));
            item["vod_remarks"] = json!(format!("更新至 {site_index} 集"));
            item["vod_score"] = json!(site_index + 1);
        }
        item
    }

    fn fixture(site_count: usize, items_per_site: usize) -> (Vec<Value>, Vec<Value>, Value) {
        let mut results = Vec::new();
        let mut browse_results = Vec::new();
        for site_index in 0..site_count {
            let list: Vec<_> = (0..items_per_site)
                .map(|item_index| vod(site_index, item_index))
                .collect();
            let source = json!({"siteKey":format!("site-{site_index:02}"),"list":list});
            if site_index % 2 == 0 {
                results.push(source);
            } else {
                browse_results.push(source);
            }
        }
        let detail = json!({
            "siteKey":"site-00",
            "vod_id":"site-00-target",
            "vod_name":"固定基准目标",
            "type_name":"电视剧"
        });
        (results, browse_results, detail)
    }

    fn percentile(sorted: &[u128], percent: usize) -> u128 {
        let rank = (sorted.len() * percent).div_ceil(100).saturating_sub(1);
        sorted[rank.min(sorted.len() - 1)]
    }

    #[test]
    fn sources_for_streams_both_result_sets_with_stable_order_and_commentary_filter() {
        let (_folder, dom, mut ui) = test_support::build(harness);
        let item = |site: &str, id: &str, name: &str, pic: &str, remarks: &str, score: u8| {
            json!({
                "siteKey":site,
                "vod_id":id,
                "vod_name":name,
                "type_name":"电影",
                "vod_year":"2024",
                "vod_pic":pic,
                "vod_remarks":remarks,
                "vod_score":score
            })
        };
        let detail = item("site-current", "current", "测试电影", "", "", 0);
        let current = detail.clone();
        let low = item("site-low", "low", "测试电影", "", "完结", 0);
        let high = item("site-high", "high", "测试电影", "poster", "", 4);
        let commentary = item(
            "site-commentary",
            "commentary",
            "测试电影（解说）",
            "poster",
            "完结",
            9,
        );

        let (filtered_ids, unfiltered_ids) = dom.in_runtime(|| {
            ui.results.set(vec![json!({
                "siteKey":"site-current",
                "list":[current, low]
            })]);
            ui.browse_results.set(vec![json!({
                "siteKey":"site-high",
                "list":[high, commentary]
            })]);

            let mut settings = ui.settings.peek().clone();
            settings["filterCommentary"] = json!(true);
            ui.settings.set(settings);
            let filtered = sources_for(ui, &detail)
                .iter()
                .map(|source| s(source, "vod_id"))
                .collect::<Vec<_>>();

            let mut settings = ui.settings.peek().clone();
            settings["filterCommentary"] = json!(false);
            ui.settings.set(settings);
            let unfiltered = sources_for(ui, &detail)
                .iter()
                .map(|source| s(source, "vod_id"))
                .collect::<Vec<_>>();

            (filtered, unfiltered)
        });

        assert_eq!(filtered_ids, ["current", "high", "low"]);
        assert_eq!(unfiltered_ids, ["current", "commentary", "high", "low"]);
    }

    #[test]
    #[ignore = "manual sources_for performance baseline"]
    fn repeated_fixed_scale_sources_for_baseline() {
        let (_folder, dom, mut ui) = test_support::build(harness);
        for (site_count, items_per_site) in [(5, 30), (20, 30), (5, 500)] {
            let (results, browse_results, detail) = fixture(site_count, items_per_site);
            dom.in_runtime(|| {
                ui.results.set(results);
                ui.browse_results.set(browse_results);
            });

            let mut samples = Vec::with_capacity(SAMPLES);
            dom.in_runtime(|| {
                for _ in 0..WARMUP_CALLS {
                    black_box(sources_for(ui, &detail));
                }
                for _ in 0..SAMPLES {
                    let started = Instant::now();
                    for _ in 0..CALLS_PER_SAMPLE {
                        black_box(sources_for(ui, &detail));
                    }
                    samples.push(started.elapsed().as_nanos() / CALLS_PER_SAMPLE as u128);
                }
            });
            samples.sort_unstable();
            println!(
                "sources_for baseline {site_count}x{items_per_site} ({} total): p50={:.3} us/op p95={:.3} us/op, {} samples x {} calls",
                site_count * items_per_site,
                samples[SAMPLES / 2] as f64 / 1_000.0,
                percentile(&samples, 95) as f64 / 1_000.0,
                SAMPLES,
                CALLS_PER_SAMPLE
            );
        }
    }
}

#[cfg(test)]
mod episode_button_list_benchmark_tests {
    use super::*;
    use crate::ui::test_support;
    use dioxus::core::{DynamicNode, ElementId, TemplateAttribute, TemplateNode, VNode};
    use std::{any::Any, hint::black_box, rc::Rc, time::Instant};

    const WARMUP_EVENTS: usize = 12;
    const SAMPLES: usize = 35;

    fn harness() -> Element {
        let ui = test_support::provide_ui();
        let episodes = use_hook(|| {
            let settings = ui.settings.read();
            Rc::new(array(&settings["episodeButtonBenchmarkEpisodes"]).to_vec())
        });
        let page = ui.page.read().clone();
        rsx! {
            EpisodeButtonList {
                key:"{page:?}",
                episodes:episodes.clone()
            }
        }
    }

    #[component]
    fn EpisodeButtonList(episodes: Rc<Vec<Value>>) -> Element {
        let ui = use_context::<Ui>();
        let active_index = match ui.page.read().clone() {
            Page::Player(_, _, _, index) => index,
            _ => usize::MAX,
        };
        rsx! {
            div {
                class:"player-episodes",
                for (index, episode) in episodes.iter().enumerate() {
                    EpisodeButton {
                        key:"{index}",
                        episode:episode.clone(),
                        page:Page::Player("benchmark".into(), "fixture".into(), 0, index),
                        active:index == active_index
                    }
                }
            }
        }
    }

    fn fixture(episode_count: usize) -> Value {
        Value::Array(
            (0..episode_count)
                .map(|index| json!({"name":format!("基准剧集 {index:04}")}))
                .collect(),
        )
    }

    fn find_click_listener(node: &VNode, dom: &VirtualDom) -> Option<ElementId> {
        fn in_template(
            template: &TemplateNode,
            node: &VNode,
            dom: &VirtualDom,
        ) -> Option<ElementId> {
            let TemplateNode::Element {
                attrs, children, ..
            } = template
            else {
                return None;
            };
            let listener = attrs.iter().find_map(|attribute| match attribute {
                TemplateAttribute::Dynamic { id }
                    if node
                        .dynamic_attrs
                        .get(*id)
                        .is_some_and(|attrs| attrs.iter().any(|attr| attr.name == "onclick")) =>
                {
                    node.mounted_dynamic_attribute(*id, dom)
                }
                _ => None,
            });
            listener.or_else(|| {
                children
                    .iter()
                    .find_map(|child| in_template(child, node, dom))
            })
        }

        node.template
            .roots
            .iter()
            .find_map(|root| in_template(root, node, dom))
    }

    fn episode_button_listener(dom: &VirtualDom, target_index: usize) -> ElementId {
        fn visit(node: &VNode, dom: &VirtualDom, target_index: &mut usize) -> Option<ElementId> {
            for (index, child) in node.dynamic_nodes.iter().enumerate() {
                match child {
                    DynamicNode::Fragment(nodes) => {
                        for child in nodes {
                            if let Some(listener) = visit(child, dom, target_index) {
                                return Some(listener);
                            }
                        }
                    }
                    DynamicNode::Component(component) => {
                        let is_episode_button = component.name.ends_with("EpisodeButton");
                        if is_episode_button && *target_index == 0 {
                            return component
                                .mounted_scope(index, node, dom)
                                .and_then(|scope| find_click_listener(scope.root_node(), dom));
                        }
                        if is_episode_button {
                            *target_index -= 1;
                        }
                        if let Some(listener) = component
                            .mounted_scope(index, node, dom)
                            .and_then(|scope| visit(scope.root_node(), dom, target_index))
                        {
                            return Some(listener);
                        }
                    }
                    DynamicNode::Text(_) | DynamicNode::Placeholder(_) => {}
                }
            }
            None
        }

        let mut target_index = target_index;
        visit(dom.base_scope().root_node(), dom, &mut target_index)
            .expect("目标 EpisodeButton 必须挂载 click listener")
    }

    fn percentile(sorted: &[u128], percent: usize) -> u128 {
        let rank = (sorted.len() * percent).div_ceil(100).saturating_sub(1);
        sorted[rank.min(sorted.len() - 1)]
    }

    fn event() -> Event<dyn Any> {
        Event::new(
            Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>,
            true,
        )
    }

    fn current_episode(ui: Ui) -> usize {
        match *ui.page.peek() {
            Page::Player(_, _, _, index) => index,
            _ => 0,
        }
    }

    #[test]
    #[ignore = "manual EpisodeButton VDOM performance baseline"]
    fn repeated_fixed_scale_episode_button_list_updates() {
        dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));

        for episode_count in [65, 500, 2048] {
            let episodes = fixture(episode_count);
            let (_folder, mut dom, ui) = test_support::build_with_store(harness, |store| {
                store
                    .save_settings(&json!({"episodeButtonBenchmarkEpisodes":episodes}))
                    .unwrap();
            });

            let mut event_times = Vec::with_capacity(SAMPLES);
            let mut mutation_counts = Vec::with_capacity(SAMPLES);
            for sample in 0..(WARMUP_EVENTS + SAMPLES) {
                let target_index = (current_episode(ui) + 1) % episode_count;
                let listener = episode_button_listener(&dom, target_index);
                let started = Instant::now();
                dom.runtime().handle_event("click", event(), listener);
                let mutations = dom.render_immediate_to_vec();
                let elapsed = started.elapsed().as_nanos();
                let mutation_count = mutations.edits.len();

                assert_eq!(
                    current_episode(ui),
                    target_index,
                    "click must navigate to the selected episode"
                );
                if sample >= WARMUP_EVENTS {
                    event_times.push(black_box(elapsed));
                    mutation_counts.push(black_box(mutation_count as u128));
                }
            }

            let rendered = test_support::rendered(&dom);
            let episode_button_nodes = rendered
                .components
                .iter()
                .filter(|name| name.ends_with("EpisodeButton"))
                .count();
            assert_eq!(episode_button_nodes, episode_count);

            event_times.sort_unstable();
            mutation_counts.sort_unstable();
            println!(
                "EpisodeButton VDOM baseline {episode_count} episodes: event+VDOM p50={:.3} us p95={:.3} us; mutation edits p50={} p95={}; EpisodeButton component nodes={} total component nodes={}",
                percentile(&event_times, 50) as f64 / 1_000.0,
                percentile(&event_times, 95) as f64 / 1_000.0,
                percentile(&mutation_counts, 50),
                percentile(&mutation_counts, 95),
                episode_button_nodes,
                rendered.components.len()
            );
        }
    }
}

fn default_line(detail: &Value) -> usize {
    array(&detail["lines"])
        .iter()
        .position(|v| {
            array(&v["episodes"])
                .first()
                .is_some_and(|v| media::is_direct(&s(v, "url")))
        })
        .unwrap_or(0)
}

fn normalize_episode_name(name: &str) -> String {
    name.chars()
        .filter(|character| !character.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn episode_index_for_source(
    current_name: &str,
    fallback_index: usize,
    target_episodes: &[Value],
) -> usize {
    let current_name = normalize_episode_name(current_name);
    if !current_name.is_empty()
        && let Some(index) = target_episodes
            .iter()
            .position(|episode| normalize_episode_name(&s(episode, "name")) == current_name)
    {
        return index;
    }
    fallback_index.min(target_episodes.len().saturating_sub(1))
}

fn playback_subtitle(value: &Value) -> (Option<crate::subtitle::SubtitleTrack>, String) {
    match crate::subtitle::SubtitleTrack::from_result(value) {
        Ok(subtitle) => {
            let warning = s(value, "subtitleError");
            (
                subtitle,
                if warning.is_empty() {
                    String::new()
                } else {
                    format!("字幕加载失败：{warning}")
                },
            )
        }
        Err(error) => (None, format!("字幕加载失败：{error:#}")),
    }
}

fn playback_address(result: &Value, selected: &str) -> String {
    if result["ok"] != true {
        return String::new();
    }
    array(&result["urls"])
        .iter()
        .find(|variant| !selected.is_empty() && s(variant, "url") == selected)
        .map(|variant| s(variant, "url"))
        .unwrap_or_else(|| s(result, "url"))
}

fn native_subtitle_source(result: &Value, selected: usize) -> Option<Value> {
    if selected == usize::MAX || result["ok"] != true {
        return None;
    }
    let tracks = result["subtitles"].as_array()?;
    tracks.get(selected).or_else(|| tracks.first()).cloned()
}

#[cfg(test)]
mod tests {
    use super::{
        episode_index_for_source, native_subtitle_source, playback_address, playback_subtitle,
    };
    use base64::Engine;
    use serde_json::json;

    #[test]
    fn native_subtitle_selection_keeps_order_allows_off_and_rejects_failed_playback() {
        let value = json!({"ok":true,"subtitles":[{"label":"中文","url":"opaque-a"},{"label":"English","url":"opaque-b"}]});
        assert_eq!(native_subtitle_source(&value, 0).unwrap()["label"], "中文");
        assert_eq!(
            native_subtitle_source(&value, 1).unwrap()["label"],
            "English"
        );
        assert_eq!(native_subtitle_source(&value, 20).unwrap()["label"], "中文");
        assert!(native_subtitle_source(&value, usize::MAX).is_none());
        assert!(
            native_subtitle_source(&json!({"ok":false,"subtitles":value["subtitles"]}), 0)
                .is_none()
        );
    }

    #[test]
    fn source_switch_finds_the_same_episode_by_name() {
        let episodes = vec![json!({"name":"第 1 集"}), json!({"name":"第 3 集"})];

        assert_eq!(episode_index_for_source("第3集", 0, &episodes), 1);
    }

    #[test]
    fn source_switch_clamps_the_fallback_to_available_episodes() {
        let episodes = vec![json!({"name":"第 1 集"}), json!({"name":"第 2 集"})];

        assert_eq!(episode_index_for_source("未收录", 1, &episodes), 1);
        assert_eq!(episode_index_for_source("未收录", 9, &episodes), 1);
        assert_eq!(episode_index_for_source("未收录", 9, &[]), 0);
    }

    #[test]
    fn quality_selection_uses_only_the_current_resolved_list() {
        let result = json!({"ok":true,"url":"https://media.invalid/default.m3u8","urls":[
            {"name":"高清","url":"https://media.invalid/default.m3u8"},
            {"name":"流畅","url":"https://other.invalid/480.mp4"}
        ]});
        assert_eq!(
            playback_address(&result, ""),
            "https://media.invalid/default.m3u8"
        );
        assert_eq!(
            playback_address(&result, "https://other.invalid/480.mp4"),
            "https://other.invalid/480.mp4"
        );
        assert_eq!(
            playback_address(&result, "https://stale.invalid/old.mp4"),
            "https://media.invalid/default.m3u8"
        );
        assert!(
            playback_address(
                &json!({"ok":false,"url":"https://media.invalid/bad.mp4"}),
                ""
            )
            .is_empty()
        );
    }

    #[test]
    fn subtitle_conversion_warnings_remain_visible_without_replacing_the_video() {
        let resolved = json!({"ok":true,"url":"https://video.invalid/episode.mp4","subtitle":null,"subtitleError":"字幕必须先转换为 WebVTT"});
        let (subtitle, warning) = playback_subtitle(&resolved);
        assert!(subtitle.is_none());
        assert_eq!(warning, "字幕加载失败：字幕必须先转换为 WebVTT");
        assert_eq!(resolved["url"], "https://video.invalid/episode.mp4");
        assert_eq!(resolved["ok"], true);
    }

    #[test]
    fn subtitle_display_validates_tracks_and_does_not_warn_when_no_subtitle_exists() {
        let url = format!(
            "data:text/vtt;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(b"WEBVTT\n")
        );
        let track = json!({"url":url,"kind":"vtt","label":"字幕"});
        let (subtitle, warning) = playback_subtitle(&json!({"subtitle":track}));
        assert!(warning.is_empty());
        assert_eq!(subtitle.unwrap().url, url);
        let (subtitle, warning) = playback_subtitle(
            &json!({"subtitle":{"url":"javascript:alert(1)","kind":"vtt","label":"字幕"}}),
        );
        assert!(subtitle.is_none());
        assert!(warning.starts_with("字幕加载失败："));
        assert!(playback_subtitle(&json!({})).1.is_empty());
    }
}

#[component]
pub(super) fn Detail(site_key: String, vod_id: String) -> Element {
    let ui = use_context::<Ui>();
    if ui
        .backend()
        .sources
        .site(&site_key)
        .is_ok_and(|site| site["spiderClass"] == "com.github.catvod.spider.Config")
    {
        rsx! { SourceAccountAction {site_key, action:vod_id} }
    } else if ui
        .backend()
        .sources
        .site(&site_key)
        .is_ok_and(|site| site["spiderClass"] == "com.github.catvod.spider.PanMarket")
    {
        rsx! { PanMarketPanel {key:"{site_key}:{vod_id}",site_key,entry:vod_id} }
    } else {
        rsx! { MediaDetail {site_key,vod_id} }
    }
}
#[component]
fn MediaDetail(site_key: String, vod_id: String) -> Element {
    let ui = use_context::<Ui>();
    let key = site_key.clone();
    let id = vod_id.clone();
    let detail = use_resource(move || {
        let key = key.clone();
        let id = id.clone();
        async move {
            ui.backend()
                .catalogue
                .detail(&key, &id)
                .await
                .map_err(|e| format!("{e:#}"))
        }
    });
    let mut line = use_signal(|| 0usize);
    let mut reversed = use_signal(|| false);
    let mut desc_open = use_signal(|| false);
    use_effect(move || {
        if let Some(Ok(detail)) = detail.read().as_ref() {
            line.set(default_line(detail));
        }
    });
    let result = detail.read().clone();
    let preview = ui
        .results
        .read()
        .iter()
        .chain(ui.browse_results.read().iter())
        .flat_map(|v| array(&v["list"]))
        .find(|v| s(v, "siteKey") == site_key && s(v, "vod_id") == vod_id);
    let data = result
        .as_ref()
        .and_then(|v| v.as_ref().ok())
        .cloned()
        .or(preview)
        .unwrap_or_else(|| json!({"siteKey":site_key,"vod_id":vod_id}));
    let loaded = matches!(result, Some(Ok(_)));
    let lines = array(&data["lines"]);
    let episodes = array(&lines.get(*line.read()).unwrap_or(&Value::Null)["episodes"]);
    let count: usize = lines.iter().map(|v| array(&v["episodes"]).len()).sum();
    let favorited = array(&ui.library.read()["favorites"])
        .iter()
        .any(|v| v["siteKey"] == data["siteKey"] && v["vodId"] == data["vod_id"]);
    let alternatives = sources_for(ui, &data);
    let detail_for_play = data.clone();
    let detail_for_favorite = data.clone();
    rsx! {div{class:"page",div{class:"detail-head",button{class:"btn btn-sm",onclick:move|_|ui.go(ui.origin.peek().clone()),Icon{name:"chevron-left",size:14}"返回"}span{class:"text-3 fs-12",{s(&data,"siteName")}}}
        if let Some(Err(error))=result{Empty{title:"获取详情失败",desc:error,button{class:"btn",onclick:move|_|ui.go(Page::Sites),"检查影视源"}}}else{
            div{class:"detail-hero",div{class:"poster-detail",Poster{src:s(&data,"vod_pic"),name:s(&data,"vod_name")}}div{class:"detail-info",h1{class:"detail-title",{s(&data,"vod_name")}}div{class:"detail-meta",if number(&data["vod_score"],0.0)>0.0{span{class:"detail-score",{s(&data,"vod_score")}}}for value in [s(&data,"type_name"),s(&data,"vod_year"),s(&data,"vod_area"),s(&data,"vod_lang"),s(&data,"vod_remarks")].into_iter().filter(|v|!v.is_empty()){span{class:"tag tag-outline","{value}"}}}div{class:"detail-crew",for (key,label) in [("vod_director","导演"),("vod_actor","主演")]{if !s(&data,key).is_empty(){div{span{class:"text-3","{label} "}{s(&data,key)}}}}if !s(&data,"vod_content").is_empty(){div{class:if *desc_open.read(){"detail-desc open"}else{"detail-desc"},{s(&data,"vod_content")}button{class:"detail-desc-toggle",onclick:move|_|desc_open.toggle(),if *desc_open.read(){"收起"}else{"展开"}}}}}
                if !loaded{div{class:"detail-pending",span{class:"spin"}"正在获取线路与剧集…"}}else if !lines.is_empty(){div{class:"detail-actions",button{class:"btn btn-primary",onclick:move|_|ui.go(Page::Player(s(&detail_for_play,"siteKey"),s(&detail_for_play,"vod_id"),*line.peek(),0)),Icon{name:"play",size:15}"立即播放"}button{class:"btn",onclick:move|_|{ui.report(ui.backend().store.toggle_favorite(favorite(&detail_for_favorite)));ui.refresh();},Icon{name:"star",size:15}if favorited{"已收藏"}else{"收藏"}}span{class:"text-3 fs-12","共 {lines.len()} 条线路，{count} 个剧集"}}}else{div{class:"banner banner-warn","这个站点没有返回可播放的剧集地址，换一个来源试试。"}}
            }}
            if alternatives.len()>1{div{class:"section",id:"source-picker",div{class:"section-head",div{class:"section-title","选择片源"}span{class:"text-3 fs-12","同一部影片在 {alternatives.len()} 个站点上都有"}}div{class:"source-list",for source in alternatives{SourceItem{key:"{vod_key(&source)}",source,current_key:site_key.clone(),current_id:vod_id.clone(),playing:false,episode_name:String::new(),episode_index:0}}}}}
            if loaded&&!lines.is_empty(){div{class:"section",div{class:"section-head",div{class:"section-title","选集"}button{class:"btn btn-sm",onclick:move|_|reversed.toggle(),Icon{name:"filter",size:13}if *reversed.read(){"正序"}else{"倒序"}}}div{class:"chips",for (index,item) in lines.iter().enumerate(){button{class:if index==*line.read(){"chip active"}else{"chip"},onclick:move|_|line.set(index),{s(item,"name")}span{class:"chip-count",{array(&item["episodes"]).len().to_string()}}}}}div{class:"episode-grid",for (index,episode) in episodes.iter().enumerate().collect::<Vec<_>>().into_iter().rev().filter(|_|*reversed.read()).chain(episodes.iter().enumerate().filter(|_|!*reversed.read())){EpisodeButton{key:"{index}",episode:episode.clone(),page:Page::Player(site_key.clone(),vod_id.clone(),*line.read(),index),active:false}}}}}
        }
    }}
}
#[component]
fn SourceItem(
    source: Value,
    current_key: String,
    current_id: String,
    playing: bool,
    episode_name: String,
    episode_index: usize,
) -> Element {
    let ui = use_context::<Ui>();
    let active = s(&source, "siteKey") == current_key && s(&source, "vod_id") == current_id;
    let target = if playing {
        Page::PlayerByEpisodeName(
            s(&source, "siteKey"),
            s(&source, "vod_id"),
            episode_index,
            episode_name,
        )
    } else {
        Page::Detail(s(&source, "siteKey"), s(&source, "vod_id"))
    };
    rsx! {a{href:"#",class:if active{"source-item active"}else{"source-item"},onclick:move|e|{e.prevent_default();if !active{ui.go(target.clone());}},span{class:if active{"source-icon on"}else{"source-icon"},Icon{name:if active{"check"}else{"play"},size:14}}div{class:"source-main",div{class:"source-name",{s(&source,"siteName")}if active{span{class:"tag tag-accent","正在看"}}}div{class:"source-sub",{s(&source,"vod_remarks")}}}if !active{span{class:"source-go","切换" Icon{name:"chevron-right",size:13}}}}}
}
#[component]
fn EpisodeButton(episode: Value, page: Page, active: bool) -> Element {
    let ui = use_context::<Ui>();
    rsx! {button{class:if active{"episode episode-sm active"}else{"episode"},title:s(&episode,"name"),onclick:move|_|ui.go(page.clone()),{s(&episode,"name")}}}
}
#[component]
pub(super) fn Player(
    site_key: String,
    vod_id: String,
    line_index: usize,
    ep_index: usize,
    episode_name: Option<String>,
) -> Element {
    let ui = use_context::<Ui>();
    let detail_site_key = site_key.clone();
    let detail_vod_id = vod_id.clone();
    let detail = use_resource(move || {
        let key = detail_site_key.clone();
        let id = detail_vod_id.clone();
        async move {
            ui.backend()
                .catalogue
                .detail(&key, &id)
                .await
                .map_err(|e| format!("{e:#}"))
        }
    });
    let result = detail.read().clone();
    match result {
        None => rsx! {div{class:"page",Loading{text:"正在加载影片信息…"}}},
        Some(Err(error)) => rsx! {div{class:"page",Empty{title:"无法加载影片",desc:error}}},
        Some(Ok(detail)) => {
            let (line_index, ep_index) = if let Some(episode_name) = episode_name {
                let line_index = default_line(&detail);
                let episodes = array(&detail["lines"][line_index]["episodes"]);
                (
                    line_index,
                    episode_index_for_source(&episode_name, ep_index, &episodes),
                )
            } else {
                (line_index, ep_index)
            };
            let episode_key = format!("{site_key}:{vod_id}:{line_index}:{ep_index}");
            rsx! {EpisodePlayer{key:"{episode_key}",detail,line_index,ep_index}}
        }
    }
}
#[component]
fn EpisodePlayer(detail: Value, line_index: usize, ep_index: usize) -> Element {
    let mut ui = use_context::<Ui>();
    let line = detail["lines"][line_index].clone();
    let episodes = array(&line["episodes"]);
    let episode = episodes.get(ep_index).cloned().unwrap_or(Value::Null);
    let raw = s(&episode, "url");
    let detail2 = detail.clone();
    let line2 = line.clone();
    let raw2 = raw.clone();
    let mut retry = use_signal(|| 0u64);
    let mut quality = use_signal(String::new);
    let mut quality_busy = use_signal(|| false);
    let mut subtitle_choice = use_signal(|| 0_usize);
    let mut subtitle_busy = use_signal(|| false);
    let mut autoplay = use_signal(|| true);
    let mut session = use_signal(String::new);
    let danmaku = use_signal(Vec::<Value>::new);
    let cancel = use_hook(move || ui.backend().shutdown.child_token());
    let resolve_owner =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<CancellationToken>)));
    let cleanup = cancel.clone();
    use_drop(move || cleanup.cancel());
    let subtitle_cancel = cancel.clone();
    let mut resolved = use_resource(move || {
        let detail = detail2.clone();
        let line = line2.clone();
        let raw = raw2.clone();
        let cancel = cancel.clone();
        let resolve_owner = resolve_owner.clone();
        let _ = *retry.read();
        async move {
            let cancel = cancel.child_token();
            if let Some(previous) = resolve_owner.borrow_mut().replace(cancel.clone()) {
                previous.cancel();
            }
            if raw.is_empty() {
                return Err("这条线路没有这个集数，换一条线路试试".into());
            }
            ui.backend()
                .media
                .resolve(
                    &raw,
                    &json!({"siteKey":detail["siteKey"],"flag":line["name"]}),
                    &cancel,
                )
                .await
                .map_err(|e| format!("{e:#}"))
        }
    });
    let loaded_subtitle = use_resource(move || {
        let source = resolved
            .read()
            .as_ref()
            .and_then(|value| value.as_ref().ok())
            .and_then(|value| native_subtitle_source(value, *subtitle_choice.read()));
        let cancel = subtitle_cancel.child_token();
        async move {
            let _guard = cancel.clone().drop_guard();
            let Some(source) = source else {
                return (String::new(), Ok(None));
            };
            let address = s(&source, "url");
            let result = ui
                .backend()
                .media
                .load_subtitle(&source, &cancel)
                .await
                .map(Some)
                .map_err(|error| format!("{error:#}"));
            (address, result)
        }
    });
    let result = resolved.read().clone();
    let address = result
        .as_ref()
        .and_then(|v| v.as_ref().ok())
        .map(|value| playback_address(value, &quality.read()))
        .unwrap_or_default();
    let variants = result
        .as_ref()
        .and_then(|value| value.as_ref().ok())
        .filter(|value| value["ok"] == true)
        .map(|value| array(&value["urls"]))
        .unwrap_or_default();
    let file_selection = result
        .as_ref()
        .and_then(|value| value.as_ref().ok())
        .is_some_and(|value| value["selectionKind"] == "file");
    let needs_selection = file_selection && address.is_empty() && !variants.is_empty();
    let (mut subtitle, mut subtitle_error) =
        match result.as_ref().and_then(|value| value.as_ref().ok()) {
            Some(value) => playback_subtitle(value),
            None => (None, String::new()),
        };
    let subtitle_sources = result
        .as_ref()
        .and_then(|value| value.as_ref().ok())
        .filter(|value| value["ok"] == true)
        .map(|value| array(&value["subtitles"]))
        .unwrap_or_default();
    let selected_subtitle = result
        .as_ref()
        .and_then(|value| value.as_ref().ok())
        .and_then(|value| native_subtitle_source(value, *subtitle_choice.read()));
    let mut subtitle_pending = false;
    if !subtitle_sources.is_empty() {
        subtitle = None;
        subtitle_error.clear();
        if let Some(source) = selected_subtitle {
            let expected = s(&source, "url");
            match loaded_subtitle.read().as_ref() {
                Some((address, result)) if address == &expected => match result {
                    Ok(track) => subtitle = track.clone(),
                    Err(error) => subtitle_error = format!("字幕加载失败：{error}"),
                },
                _ => subtitle_pending = true,
            }
        }
    }
    let source_danmaku = result
        .as_ref()
        .and_then(|value| value.as_ref().ok())
        .filter(|value| value["ok"] == true)
        .map(|value| json!({"danmaku":value["danmaku"],"sourceDanmaku":value["sourceDanmaku"]}))
        .unwrap_or_else(|| json!({}));
    let error = result
        .as_ref()
        .and_then(|v| match v {
            Err(error) => Some(error.clone()),
            Ok(v) if v["ok"] != true => Some(s(v, "error")),
            _ => None,
        })
        .unwrap_or_default();
    let entry = json!({"siteKey":detail["siteKey"],"siteName":detail["siteName"],"vodId":detail["vod_id"],"name":detail["vod_name"],"pic":detail["vod_pic"],"lineIndex":line_index,"epIndex":ep_index,"epName":episode["name"]});
    let input = json!({"vodName":detail["vod_name"],"typeName":detail["type_name"],"year":detail["vod_year"],"area":detail["vod_area"],"actor":detail["vod_actor"],"director":detail["vod_director"],"score":detail["vod_score"],"remarks":detail["vod_remarks"],"content":detail["vod_content"],"epName":episode["name"],"epIndex":ep_index,"epTotal":episodes.len(),"lineName":line["name"]});
    let back = Page::Detail(s(&detail, "siteKey"), s(&detail, "vod_id"));
    let prev = Page::Player(
        s(&detail, "siteKey"),
        s(&detail, "vod_id"),
        line_index,
        ep_index.saturating_sub(1),
    );
    let next = Page::Player(
        s(&detail, "siteKey"),
        s(&detail, "vod_id"),
        line_index,
        ep_index + 1,
    );
    let alternatives = sources_for(ui, &detail);
    let clipboard = address.clone();
    let browser = media_address_label(if address.is_empty() { &raw } else { &address });
    let shown_address = media_address_label(&raw);
    let title = format!("{} {}", s(&detail, "vod_name"), s(&episode, "name"));
    // A resource retains its previous value while refreshing. Clear it before
    // remounting so a retired opaque media session cannot be attached again.
    let mut retry_playback = move |_| {
        session.set(String::new());
        quality.set(String::new());
        quality_busy.set(false);
        resolved.clear();
        retry += 1;
    };
    rsx! {div{class:"page page-player",div{class:"detail-head",button{class:"btn btn-sm",onclick:move|_|ui.go(back.clone()),Icon{name:"chevron-left",size:14}"返回"}span{class:"detail-title-inline",{s(&detail,"vod_name")}}span{class:"text-3 fs-12",{s(&line,"name")}" · "{s(&episode,"name")}}}
        div{class:"player-layout",div{class:"player-main",if !address.is_empty() && !subtitle_pending {PlaybackStage{key:"{address}:{retry}:{subtitle_choice}",address:address.clone(),title,entry,subtitle,autoplay:*autoplay.read(),onsession:move |_|{},onready:move |id|session.set(id),onretry:retry_playback}}else{div{class:"player-stage",if needs_selection {div{class:"player-stage-note",role:"status","种子包含多个媒体文件，请先选择播放文件。"}}else if subtitle_pending {div{class:"player-stage-note",span{class:"spin"}"正在由 Rust 加载字幕…"}}else if result.is_none(){div{class:"player-stage-note",span{class:"spin"}"这条线路给的不是直链，正在换播放地址…"}}}}
            if variants.len()>1 || needs_selection { PlaybackQuality { variants,address:address.clone(),file_selection,busy:*quality_busy.read(),onchoose:move |address:String|{
                if *quality_busy.peek(){return;}
                quality_busy.set(true);
                let current=if needs_selection { String::new() } else { session.peek().clone() };
                let generation=*retry.peek();
                spawn(async move{
                    if let Some(should_play)=ui.report(ui.backend().prepare_quality_switch(&current).await){
                        if *retry.peek()!=generation {return;}
                        autoplay.set(should_play);
                        quality.set(address);
                    }
                    if *retry.peek()==generation {quality_busy.set(false);}
                });
            } } }
            if !subtitle_sources.is_empty() { PlaybackSubtitles { sources:subtitle_sources,selected:*subtitle_choice.read(),busy:*subtitle_busy.read(),onchoose:move |index| {
                if *subtitle_busy.peek() { return; }
                subtitle_busy.set(true);
                let current = session.peek().clone();
                spawn(async move {
                    if let Some(should_play) = ui.report(ui.backend().prepare_quality_switch(&current).await) {
                        autoplay.set(should_play);
                        subtitle_choice.set(index);
                    }
                    subtitle_busy.set(false);
                });
            } } }
            if !error.is_empty(){div{class:"banner banner-danger","{error}" button{class:"btn btn-sm",onclick:move |_|retry_playback(()),"重试"}}}
            if !subtitle_error.is_empty(){div{class:"banner banner-danger",role:"alert","{subtitle_error}"}}
            DanmakuPanel{title:s(&detail,"vod_name"),danmaku,session,source:source_danmaku}
            div{class:"player-bar",button{class:"btn btn-sm",disabled:ep_index==0,onclick:move|_|ui.go(prev.clone()),Icon{name:"chevron-left",size:13}"上一集"}button{class:"btn btn-sm",disabled:ep_index+1>=episodes.len(),onclick:move|_|ui.go(next.clone()),"下一集" Icon{name:"chevron-right",size:13}}span{class:"grow"}button{class:"btn btn-sm",disabled:clipboard.is_empty(),onclick:move|_|{let text=clipboard.clone();spawn(async move{copy(ui,&text).await;});},Icon{name:"link",size:13}"复制地址"}}
            div{class:"field-hint mono",title:browser,aria_label:"当前播放地址","{shown_address}"}
            AiSummary{input}
        }aside{class:"player-side",div{class:"player-side-head",Poster{src:s(&detail,"vod_pic"),name:s(&detail,"vod_name"),class:"poster-side"}div{div{class:"player-side-title",{s(&detail,"vod_name")}}div{class:"text-3 fs-12",{s(&line,"name")}}div{class:"text-3 fs-12","第 {ep_index+1} / {episodes.len()} 集"}}}
            div{class:"player-sources",div{class:"player-side-label","片源"}div{class:"source-chips",for source in alternatives{SourceItem{source,current_key:s(&detail,"siteKey"),current_id:s(&detail,"vod_id"),playing:true,episode_name:s(&episode,"name"),episode_index:ep_index}}}button{class:"btn btn-sm",onclick:move|_|{let name=s(&detail,"vod_name");spawn(async move{let svc=ui.backend();if let Some(result)=ui.report(svc.catalogue.search(&name,json!({}),None).await){ui.search_key.set(None);ui.results.set(array(&result["results"]));}});},Icon{name:"search",size:13}"找其它片源"}}
            div{class:"chips",for (index,item) in array(&detail["lines"]).iter().enumerate(){EpisodeButton{episode:item.clone(),page:Page::Player(s(&detail,"siteKey"),s(&detail,"vod_id"),index,ep_index.min(array(&item["episodes"]).len().saturating_sub(1))),active:index==line_index}}}div{class:"player-episodes",for (index,episode) in episodes.iter().cloned().enumerate(){EpisodeButton{episode,page:Page::Player(s(&detail,"siteKey"),s(&detail,"vod_id"),line_index,index),active:index==ep_index}}}
        }}
    }}
}

#[cfg(test)]
mod search_cache_tests {
    use super::*;
    use crate::ui::test_support;
    use dioxus::core::{DynamicNode, ElementId, TemplateAttribute, TemplateNode, VNode};
    use std::{any::Any, time::Duration};

    fn harness() -> Element {
        test_support::provide_ui();
        let detail = json!({"siteKey":"","vod_id":"fixture","vod_name":"其它片源测试","lines":[{"episodes":[]}]});
        rsx! { EpisodePlayer { detail, line_index:0, ep_index:0 } }
    }

    fn search_button(dom: &VirtualDom) -> ElementId {
        fn element(template: &TemplateNode, node: &VNode, dom: &VirtualDom) -> Option<ElementId> {
            let TemplateNode::Element {
                tag,
                attrs,
                children,
                ..
            } = template
            else {
                return None;
            };
            if *tag == "button"
                && children.iter().any(
                    |child| matches!(child, TemplateNode::Text { text } if *text == "找其它片源"),
                )
            {
                return attrs.iter().find_map(|attribute| match attribute {
                    TemplateAttribute::Dynamic { id } => node.mounted_dynamic_attribute(*id, dom),
                    _ => None,
                });
            }
            children.iter().find_map(|child| element(child, node, dom))
        }
        fn visit(node: &VNode, dom: &VirtualDom) -> Option<ElementId> {
            node.template
                .roots
                .iter()
                .find_map(|root| element(root, node, dom))
                .or_else(|| {
                    node.dynamic_nodes
                        .iter()
                        .enumerate()
                        .find_map(|(index, child)| match child {
                            DynamicNode::Fragment(nodes) => {
                                nodes.iter().find_map(|node| visit(node, dom))
                            }
                            DynamicNode::Component(component) => component
                                .mounted_scope(index, node, dom)
                                .and_then(|scope| visit(scope.root_node(), dom)),
                            _ => None,
                        })
                })
        }
        visit(dom.base_scope().root_node(), dom).expect("播放器必须提供找其它片源按钮")
    }

    #[tokio::test]
    async fn finding_other_sources_invalidates_the_previous_search_cache() {
        let (_folder, mut dom, mut ui) = test_support::build_with_store(harness, |store| {
            store
                .save_settings(&json!({"danmaku":{"enabled":false}}))
                .unwrap();
        });
        let revision = ui.backend().sources.revision();
        dom.in_runtime(|| {
            ui.search_key.set(Some(("旧搜索".into(), revision)));
            ui.results
                .set(vec![json!({"siteKey":"previous","list":[]})]);
        });
        dom.render_immediate_to_vec();
        let id = search_button(&dom);
        dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
        let event = Event::new(
            Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>,
            true,
        );
        dom.runtime().handle_event("click", event, id);
        for _ in 0..100 {
            dom.render_immediate_to_vec();
            if ui.results.peek().is_empty() {
                assert!(
                    ui.search_key.peek().is_none(),
                    "替换片源结果后不得复用旧关键词缓存"
                );
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(10), dom.wait_for_work()).await;
        }
        panic!("找其它片源未完成：{}", test_support::rendered(&dom).text);
    }
}

#[cfg(test)]
mod transport_address_tests {
    use super::*;
    use crate::ui::test_support;
    use tokio::time::{Duration, timeout};

    fn harness() -> Element {
        let ui = test_support::provide_ui();
        let address = s(&ui.settings.read(), "fixtureTransportAddress");
        let detail = json!({"siteKey":"","vod_id":"fixture","vod_name":"Transport DOM fixture","lines":[
            {"name":"本地线路","episodes":[{"name":"第一集","url":address}]}
        ]});
        rsx! {EpisodePlayer {detail,line_index:0,ep_index:0}}
    }

    fn assert_hidden(dom: &VirtualDom, address: &str, label: &str) {
        let view = test_support::rendered(dom);
        assert!(view.text.contains(label), "{}", view.text);
        let rendered = format!("{}\n{}", view.text, view.attributes);
        for secret in [
            address,
            "private-host.invalid",
            "private-user",
            "private-password",
            "private-path",
            "private-key",
            "239.123.45.67",
            "127.0.0.1:54321",
        ] {
            assert!(
                !rendered.contains(secret),
                "transport detail reached the DOM: {secret}"
            );
        }
    }

    #[tokio::test]
    async fn episode_transport_addresses_stay_hidden_before_and_after_resolution() {
        for (address, label) in [
            (
                "rtmp://private-host.invalid/live/private-path?token=private-key",
                "RTMP 直播（地址已隐藏）",
            ),
            (
                "rtsp://private-user:private-password@private-host.invalid/private-path?token=private-key",
                "RTSP 直播（地址已隐藏）",
            ),
            ("udp://@239.123.45.67:5004", "UDP 直播（地址已隐藏）"),
            ("rtp://@127.0.0.1:54321", "RTP 直播（地址已隐藏）"),
        ] {
            let (_folder, mut dom, _) = test_support::build_with_store(harness, |store| {
                store
                    .save_settings(
                        &json!({"fixtureTransportAddress":address,"danmaku":{"enabled":false}}),
                    )
                    .unwrap();
            });
            assert_hidden(&dom, address, label);
            timeout(Duration::from_secs(1), async {
                loop {
                    dom.render_immediate_to_vec();
                    if test_support::rendered(&dom)
                        .components
                        .iter()
                        .any(|name| name.ends_with("PlayerSurface"))
                    {
                        break;
                    }
                    dom.wait_for_work().await;
                }
            })
            .await
            .expect("episode transport resolution did not settle");
            assert_hidden(&dom, address, label);
        }
    }
}

#[cfg(test)]
mod flv_retry_tests {
    use super::*;
    use crate::ui::test_support;
    use axum::{
        Router,
        body::{Body, Bytes},
        http::{StatusCode, Uri},
        response::IntoResponse,
        routing::get,
    };
    use dioxus::core::{DynamicNode, ElementId, TemplateAttribute, TemplateNode, VNode};
    use std::{
        any::Any,
        convert::Infallible,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    use tokio::sync::Notify;

    struct StreamClosed(Arc<Notify>);
    impl Drop for StreamClosed {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    struct Fixture {
        base: String,
        resolves: Arc<AtomicUsize>,
        release_retry: Arc<Notify>,
        closed: Arc<Notify>,
        task: tokio::task::JoinHandle<()>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    impl Fixture {
        async fn new() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let resolves = Arc::new(AtomicUsize::new(0));
            let release_retry = Arc::new(Notify::new());
            let closed = Arc::new(Notify::new());
            let app = Router::new().fallback(get({
                let base = base.clone();
                let resolves = resolves.clone();
                let release_retry = release_retry.clone();
                let closed = closed.clone();
                move |uri: Uri| {
                    let base = base.clone();
                    let resolves = resolves.clone();
                    let release_retry = release_retry.clone();
                    let closed = closed.clone();
                    async move {
                        let payload = match uri.path() {
                            "/x/web-interface/nav" => json!({"code":0,"data":{"isLogin":false,"vipStatus":0}}),
                            "/x/player/playurl" => {
                                if resolves.fetch_add(1, Ordering::SeqCst) == 1 {
                                    release_retry.notified().await;
                                }
                                json!({"code":0,"data":{"quality":32,"format":"flv","timelength":30000,"durl":[
                                    {"order":1,"length":10000,"size":4096,"url":format!("{base}/cdn/open.flv")},
                                    {"order":2,"length":20000,"size":4096,"url":format!("{base}/cdn/part2.flv")}
                                ]}})
                            }
                            "/cdn/open.flv" => {
                                let stream = futures_util::stream::unfold(
                                    (StreamClosed(closed), false),
                                    |(guard, sent)| async move {
                                        if sent { std::future::pending::<()>().await; }
                                        Some((Ok::<_, Infallible>(Bytes::from_static(b"FLVfixture")), (guard, true)))
                                    },
                                );
                                return axum::http::Response::builder()
                                    .header("Content-Type", "video/x-flv")
                                    .body(Body::from_stream(stream)).unwrap().into_response();
                            }
                            "/cdn/part2.flv" => return ([("Content-Type", "video/x-flv")], "FLVsecond").into_response(),
                            _ => return StatusCode::NOT_FOUND.into_response(),
                        };
                        axum::Json(payload).into_response()
                    }
                }
            }));
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Self {
                base,
                resolves,
                release_retry,
                closed,
                task,
            }
        }

        fn build(&self) -> (tempfile::TempDir, VirtualDom, Ui) {
            test_support::build_with_store(harness, |store| {
                store.write("sources", &json!([{"id":"s","enabled":true,"url":format!("{}/config",self.base),"raw":{"sites":[{"key":"bili","name":"Bili fixture","type":3,"api":"csp_Bili","ext":{"cookie":"session=fixture"},"native":{"baseUrl":self.base}}]}}])).unwrap();
                let sources =
                    crate::sources::Sources::new(Arc::new(Store::open(&store.root).unwrap()))
                        .unwrap();
                let site = sources.sites().unwrap().remove(0);
                store
                    .save_settings(
                        &json!({"fixtureBiliKey":site["key"],"danmaku":{"enabled":false}}),
                    )
                    .unwrap();
            })
        }
    }

    fn harness() -> Element {
        let ui = test_support::provide_ui();
        let key = s(&ui.settings.read(), "fixtureBiliKey");
        let raw = crate::spider::make_url(&key, "B站", "42+100+32+480P");
        let detail = json!({"siteKey":key,"vod_id":"42","vod_name":"多段重试","lines":[{"name":"B站","episodes":[{"name":"第一集","url":raw}]}]});
        rsx! { EpisodePlayer { detail, line_index:0, ep_index:0 } }
    }

    fn visit<T>(node: &VNode, dom: &VirtualDom, find: &impl Fn(&VNode) -> Option<T>) -> Option<T> {
        find(node).or_else(|| {
            node.dynamic_nodes
                .iter()
                .enumerate()
                .find_map(|(index, child)| match child {
                    DynamicNode::Fragment(nodes) => {
                        nodes.iter().find_map(|node| visit(node, dom, find))
                    }
                    DynamicNode::Component(component) => component
                        .mounted_scope(index, node, dom)
                        .and_then(|scope| visit(scope.root_node(), dom, find)),
                    _ => None,
                })
        })
    }

    fn address(dom: &VirtualDom) -> Option<String> {
        visit(dom.base_scope().root_node(), dom, &|node| {
            let (address, _) = node.key.as_deref()?.split_once(".flv:")?;
            address
                .starts_with("https://crayon-inline.invalid/flv/")
                .then(|| format!("{address}.flv"))
        })
    }

    fn retry_button(dom: &VirtualDom) -> ElementId {
        fn element(template: &TemplateNode, node: &VNode, dom: &VirtualDom) -> Option<ElementId> {
            let TemplateNode::Element {
                tag,
                attrs,
                children,
                ..
            } = template
            else {
                return None;
            };
            if *tag == "button"
                && children.iter().any(
                    |child| matches!(child, TemplateNode::Text { text } if *text == "重试播放"),
                )
            {
                return attrs.iter().find_map(|attribute| match attribute {
                    TemplateAttribute::Dynamic { id } => node.mounted_dynamic_attribute(*id, dom),
                    _ => None,
                });
            }
            children.iter().find_map(|child| element(child, node, dom))
        }
        visit(dom.base_scope().root_node(), dom, &|node| {
            node.template
                .roots
                .iter()
                .find_map(|root| element(root, node, dom))
        })
        .expect("播放器错误必须显示可点击的重试播放按钮")
    }

    async fn settle(dom: &mut VirtualDom, ready: impl Fn(&VirtualDom) -> bool) {
        for _ in 0..300 {
            dom.render_immediate_to_vec();
            if ready(dom) {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(10), dom.wait_for_work()).await;
        }
        panic!("多段重试界面未就绪：{}", test_support::rendered(dom).text);
    }

    #[tokio::test]
    async fn failed_flv_retry_reresolves_from_ui_closes_old_stream_and_preserves_global_progress() {
        let fixture = Fixture::new().await;
        let (_folder, mut dom, mut ui) = fixture.build();
        settle(&mut dom, |dom| address(dom).is_some()).await;
        let original = address(&dom).unwrap();
        assert_eq!(fixture.resolves.load(Ordering::SeqCst), 1);
        let svc = ui.backend();
        let playback = crate::playback::Playback::new(svc.store.clone());
        let proxy = svc.media.start_proxy().await.unwrap();
        let source = svc
            .media
            .flv_source(&original, &proxy, "failed")
            .unwrap()
            .unwrap();
        let client = reqwest::Client::new();
        let old_segment = s(&source["segments"][0], "url");
        let mut old_response = client.get(&old_segment).send().await.unwrap();
        assert_eq!(
            old_response.chunk().await.unwrap().unwrap(),
            Bytes::from_static(b"FLVfixture")
        );
        let entry = json!({"siteKey":ui.settings.peek()["fixtureBiliKey"],"vodId":"42","lineIndex":0,"epIndex":0});
        playback.attach("failed", entry.clone()).unwrap();
        playback
            .event(
                &json!({"session":"failed","event":"timeupdate","position":15,"duration":30}),
                5000,
            )
            .unwrap();
        playback
            .event(
                &json!({"session":"failed","event":"error","position":15,"duration":30}),
                6000,
            )
            .unwrap();
        dom.in_runtime(|| {
            ui.player_event
                .set(json!({"session":"","event":"error","errorCategory":"network"}))
        });
        dom.render_immediate_to_vec();
        let id = retry_button(&dom);
        dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
        let event = Event::new(
            Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>,
            true,
        );
        dom.runtime().handle_event("click", event, id);
        settle(&mut dom, |_| fixture.resolves.load(Ordering::SeqCst) == 2).await;
        assert!(
            address(&dom).is_none(),
            "等待重新解析时不能重新挂载旧 opaque 地址"
        );
        assert!(svc.media.flv_source(&original, &proxy, "retry").is_err());
        tokio::time::timeout(Duration::from_secs(2), fixture.closed.notified())
            .await
            .expect("旧 Surface 卸载必须关闭活动上游");
        assert!(
            tokio::time::timeout(Duration::from_secs(2), old_response.chunk())
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            client.get(&old_segment).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        fixture.release_retry.notify_one();
        settle(&mut dom, |dom| address(dom).is_some()).await;
        let retried = address(&dom).unwrap();
        assert_ne!(retried, original);
        let source = svc
            .media
            .flv_source(&retried, &proxy, "retry")
            .unwrap()
            .unwrap();
        assert_eq!(source["duration"], 30000);
        assert_eq!(source["segments"][0]["duration"], 10000);
        assert_eq!(
            client
                .get(s(&source["segments"][1], "url"))
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap(),
            Bytes::from_static(b"FLVsecond")
        );
        playback.attach("retry", entry).unwrap();
        let action = playback
            .event(
                &json!({"session":"retry","event":"loadedmetadata","position":0,"duration":30}),
                7000,
            )
            .unwrap()
            .action
            .unwrap();
        assert_eq!(action["seek"], 15.0);
        let history = svc.store.read("history", json!([])).unwrap();
        assert_eq!(history[0]["position"].as_f64(), Some(15.0));
        assert_eq!(history[0]["duration"].as_f64(), Some(30.0));
        svc.media.release_flv(&retried).unwrap();
    }
}

#[component]
fn PlaybackSubtitles(
    sources: Vec<Value>,
    selected: usize,
    busy: bool,
    onchoose: EventHandler<usize>,
) -> Element {
    let selected = if selected == usize::MAX {
        "off".to_owned()
    } else {
        selected.min(sources.len().saturating_sub(1)).to_string()
    };
    let count = sources.len();
    rsx! { div { class:"player-bar",
        label { r#for:"source-subtitle", "字幕轨道" }
        select { id:"source-subtitle",class:"input",aria_label:"字幕轨道",value:selected,disabled:busy,onchange:move |event| {
            if event.value() == "off" { onchoose.call(usize::MAX); }
            else if let Ok(index) = event.value().parse::<usize>() && index < count { onchoose.call(index); }
        },
            for (index,source) in sources.iter().enumerate() { option { value:"{index}", {s(source,"label")} } }
            option { value:"off", "关闭字幕" }
        }
        if busy { span { class:"field-hint",role:"status", "正在切换字幕…" } }
    } }
}

#[component]
fn PlaybackQuality(
    variants: Vec<Value>,
    address: String,
    #[props(default)] file_selection: bool,
    busy: bool,
    onchoose: EventHandler<String>,
) -> Element {
    let selected = variants
        .iter()
        .position(|variant| s(variant, "url") == address);
    let selected_value = selected.map_or_else(String::new, |index| index.to_string());
    let label = if file_selection {
        "播放文件"
    } else {
        "播放清晰度"
    };
    let choices = variants.clone();
    rsx! { div { class:"player-bar",
        label { r#for:"source-quality", "{label}" }
        select { id:"source-quality", class:"input", aria_label:label, value:selected_value, disabled:busy, onchange:move |event| {
            if let Ok(index)=event.value().parse::<usize>()
                && Some(index)!=selected
                && let Some(variant)=choices.get(index) { onchoose.call(s(variant,"url")); }
        },
            if selected.is_none() { option { value:"", disabled:true, "请选择播放文件" } }
            for (index,variant) in variants.iter().enumerate() { option { value:"{index}", {s(variant,"name")} } }
        }
        if busy { span { class:"field-hint", role:"status", if file_selection { "正在切换文件…" } else { "正在切换清晰度…" } } }
    } }
}

#[component]
fn DanmakuPanel(
    title: String,
    mut danmaku: Signal<Vec<Value>>,
    session: Signal<String>,
    #[props(default)] source: Value,
) -> Element {
    let ui = use_context::<Ui>();
    let mut keyword = use_signal(|| title);
    let mut candidates = use_signal(Vec::<Value>::new);
    let mut episodes = use_signal(Vec::<Value>::new);
    let mut status = use_signal(String::new);
    let mut origin = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut automatic_busy = use_signal(|| false);
    let mut manual_override = use_signal(|| false);
    let mut automatic_cancel = use_signal(|| None::<CancellationToken>);
    let cancel = use_hook(move || ui.backend().shutdown.child_token());
    let cleanup = cancel.clone();
    use_drop(move || cleanup.cancel());
    let source = use_memo(use_reactive((&source,), |(source,)| source));
    let source_cancel = cancel.clone();
    use_effect(move || {
        let source = source.read().clone();
        let enabled = flag(&ui.settings.read()["danmaku"]["enabled"], true);
        let manual = *manual_override.read();
        if let Some(cancel) = automatic_cancel.peek().as_ref() {
            cancel.cancel();
        }
        automatic_busy.set(false);
        if !enabled || manual {
            return;
        }
        let request = match crate::source_danmaku::SourceDanmakuRequest::from_spider(&source) {
            Ok(Some(request)) => request,
            Ok(None) => return,
            Err(error) => {
                status.set(format!("源弹幕元数据无效：{error:#}"));
                return;
            }
        };
        let cancel = source_cancel.child_token();
        automatic_cancel.set(Some(cancel.clone()));
        automatic_busy.set(true);
        status.set("正在获取源弹幕…".into());
        spawn(async move {
            let result = ui
                .backend()
                .source_danmaku
                .load(request, cancel.clone())
                .await;
            if cancel.is_cancelled()
                || *manual_override.peek()
                || !flag(&ui.settings.peek()["danmaku"]["enabled"], true)
            {
                return;
            }
            automatic_busy.set(false);
            match result {
                Ok(result) => {
                    let provider = result.provider.as_deref().unwrap_or("原生数据源");
                    origin.set(format!("源弹幕：{provider}"));
                    danmaku.set(result.comments);
                    status.set("源弹幕已获取，等待播放器加载…".into());
                }
                Err(error) => status.set(format!("源弹幕加载失败：{error:#}")),
            }
        });
    });
    use_effect(move || {
        let current = session.read().clone();
        let items = danmaku.read().clone();
        if !current.is_empty() {
            match ui.backend().replace_danmaku(&current, &items) {
                Ok(()) if !items.is_empty() => {
                    status.set(format!("已加载{}（{} 条）", origin.peek(), items.len()))
                }
                Ok(()) if !origin.peek().is_empty() => status.set("这个剧集没有可用弹幕".into()),
                Ok(()) if status.peek().as_str() == "正在清空弹幕…" => {
                    status.set("已清空弹幕".into())
                }
                Ok(()) => {}
                Err(error) => status.set(format!("弹幕加载失败：{error:#}")),
            }
        }
    });
    use_effect(move || {
        let current = session.read().clone();
        let options = DanmakuOptions::from_settings(&ui.settings.read()["danmaku"]);
        if !current.is_empty()
            && let Err(error) = ui.backend().set_danmaku_options(&current, &options)
        {
            status.set(format!("弹幕显示设置失败：{error:#}"));
        }
    });
    let import_cancel = cancel.clone();
    let import = move |_| {
        if *busy.peek() {
            return;
        }
        manual_override.set(true);
        busy.set(true);
        let cancel = import_cancel.clone();
        spawn(async move {
            let Some(file) = rfd::AsyncFileDialog::new()
                .add_filter("Bilibili 弹幕 XML", &["xml"])
                .pick_file()
                .await
            else {
                busy.set(false);
                return;
            };
            if cancel.is_cancelled() {
                return;
            }
            let name = file.file_name().to_owned();
            let result: Result<Vec<Value>> = async {
                use tokio::io::AsyncReadExt;
                let file = tokio::fs::File::open(file.path()).await?;
                let mut bytes = Vec::new();
                file.take((crate::danmaku::MAX_XML_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
                    .await?;
                crate::danmaku::parse_bilibili_xml(&bytes)
            }
            .await;
            if cancel.is_cancelled() {
                return;
            }
            match result {
                Ok(items) => {
                    origin.set(format!("本地弹幕：{name}"));
                    danmaku.set(items);
                    status.set("弹幕已读取，等待播放器加载…".into());
                }
                Err(error) => status.set(format!("本地弹幕导入失败：{error:#}")),
            }
            busy.set(false);
        });
    };
    let search_cancel = cancel.clone();
    let search = move |_| {
        if *busy.peek() {
            return;
        }
        let title = keyword.peek().trim().to_owned();
        if title.is_empty() {
            status.set("请输入要搜索的作品名".into());
            return;
        }
        manual_override.set(true);
        let cancel = search_cancel.clone();
        busy.set(true);
        candidates.set(Vec::new());
        episodes.set(Vec::new());
        status.set("正在搜索在线弹幕…".into());
        spawn(async move {
            let result = ui.backend().danmaku.search(&title, &cancel).await;
            if cancel.is_cancelled() {
                return;
            }
            match result {
                Ok(items) => {
                    let count = items.len();
                    candidates.set(items);
                    status.set(if count == 0 {
                        "没有找到作品，请修改名称重试".into()
                    } else {
                        format!("在线搜索到 {count} 个作品，请选择作品")
                    });
                }
                Err(error) => status.set(format!("在线弹幕搜索失败：{error:#}")),
            }
            busy.set(false);
        });
    };
    let enabled = flag(&ui.settings.read()["danmaku"]["enabled"], true);
    let options = DanmakuOptions::from_settings(&ui.settings.read()["danmaku"]);
    let opacity = (options.opacity * 100.0).round() as u32;
    rsx! {
        div { class: "danmaku-panel",
            div { class: "section-head",
                div { class: "section-title", "弹幕" }
                div { class: "hstack",
                    button { class: "btn btn-sm", disabled: *busy.read(), onclick: import, "导入 XML" }
                    button { class: "btn btn-sm", title: if *automatic_busy.read() { "停止源弹幕自动加载" } else { "清空弹幕" }, disabled: *busy.read() || (danmaku.read().is_empty() && !*automatic_busy.read()), onclick: move |_| { manual_override.set(true); danmaku.set(Vec::new()); origin.set(String::new()); status.set(if session.peek().is_empty() { "已清空弹幕" } else { "正在清空弹幕…" }.into()); }, "清空" }
                }
            }
            div { class: "form-row",
                div { class: "field",
                    label { "显示弹幕" }
                    div { class: "hstack",
                        Toggle { checked: options.enabled, title: "显示或隐藏弹幕", onchange: move |visible| patch_danmaku_display(ui, "visible", json!(visible)) }
                        span { class: "fs-13 text-2", if options.enabled { "显示" } else { "隐藏" } }
                    }
                }
                div { class: "field grow",
                    label { "不透明度 · {opacity}%"
                        input { r#type: "range", aria_label: "弹幕不透明度", min: "0", max: "100", step: "1", value: "{opacity}", onchange: move |event| {
                            if let Ok(value) = event.value().parse::<u32>()
                                && value <= 100 { patch_danmaku_display(ui, "opacity", json!(f64::from(value) / 100.0)); }
                        } }
                    }
                }
                div { class: "field grow",
                    label { "字号 · {options.font_size}px"
                        input { r#type: "range", aria_label: "弹幕字号", min: "12", max: "120", step: "1", value: "{options.font_size}", onchange: move |event| {
                            if let Ok(value) = event.value().parse::<u32>()
                                && (12..=120).contains(&value) { patch_danmaku_display(ui, "fontSize", json!(value)); }
                        } }
                    }
                }
            }
            div { class: "hstack",
                input { class: "input", aria_label: "弹幕作品名", placeholder: "搜索弹幕作品名", value: "{keyword}", disabled: *busy.read() || !enabled, oninput: move |event| keyword.set(event.value()) }
                button { class: "btn btn-sm", disabled: *busy.read() || !enabled, onclick: search, if *busy.read() { span { class: "spin" } } "在线搜索" }
            }
            if !enabled { div { class: "field-hint", "在线弹幕已关闭，可在「设置 → 通用 → 弹幕服务」开启。" } }
            if !status.read().is_empty() { div { class: "field-hint", role: "status", "{status}" } }
            if !candidates.read().is_empty() {
                div { class: "danmaku-candidates",
                    for candidate in candidates.read().iter().cloned() {
                        {
                            let id = s(&candidate, "id");
                            let label = s(&candidate, "title");
                            let display_label = label.clone();
                            let cancel = cancel.clone();
                            rsx! { button { class: "btn btn-sm", disabled: *busy.read() || !enabled, onclick: move |_| {
                                if *busy.peek() { return; }
                                manual_override.set(true);
                                busy.set(true);
                                episodes.set(Vec::new());
                                status.set("正在获取作品剧集…".into());
                                let id = id.clone(); let label = label.clone(); let cancel = cancel.clone();
                                spawn(async move {
                                    let result = ui.backend().danmaku.episodes(&id, &cancel).await;
                                    if cancel.is_cancelled() { return; }
                                    match result {
                                        Ok(items) => { let empty = items.is_empty(); episodes.set(items); status.set(if empty { format!("作品「{label}」没有可用剧集") } else { format!("已选择作品：{label}，请选择剧集") }); }
                                        Err(error) => status.set(format!("获取剧集失败：{error:#}")),
                                    }
                                    busy.set(false);
                                });
                            }, "{display_label}" } }
                        }
                    }
                }
            }
            if !episodes.read().is_empty() {
                div { class: "danmaku-episodes",
                    for item in episodes.read().iter().cloned() {
                        {
                            let id = s(&item, "id");
                            let label = s(&item, "title");
                            let display_label = label.clone();
                            let cancel = cancel.clone();
                            rsx! { button { class: "chip", disabled: *busy.read() || !enabled, onclick: move |_| {
                                if *busy.peek() { return; }
                                manual_override.set(true);
                                busy.set(true);
                                status.set("正在获取在线弹幕…".into());
                                let id = id.clone(); let label = label.clone(); let cancel = cancel.clone();
                                spawn(async move {
                                    let result = ui.backend().danmaku.comments(&id, &cancel).await;
                                    if cancel.is_cancelled() { return; }
                                    match result {
                                        Ok(items) => { let empty = items.is_empty(); origin.set(format!("在线弹幕：{label}")); danmaku.set(items); status.set(if empty { "这个剧集没有可用弹幕" } else { "弹幕已获取，等待播放器加载…" }.into()); }
                                        Err(error) => status.set(format!("在线弹幕加载失败：{error:#}")),
                                    }
                                    busy.set(false);
                                });
                            }, "{display_label}" } }
                        }
                    }
                }
            }
        }
    }
}

fn patch_danmaku_display(ui: Ui, field: &str, value: Value) {
    let mut settings = ui.settings.peek()["danmaku"].clone();
    if !settings.is_object() {
        settings = json!({});
    }
    settings[field] = value;
    ui.patch(json!({"danmaku":settings}));
}

#[cfg(test)]
mod source_danmaku_tests {
    use super::*;
    use crate::{
        source_danmaku::{SourceDanmaku, SourceDanmakuOptions},
        ui::test_support,
    };
    use axum::{
        Router,
        extract::Query,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::get,
    };
    use dioxus::core::{AttributeValue, ElementId, Mutation};
    use std::{
        any::Any,
        collections::HashMap,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    use tokio::sync::Notify;

    struct Fixture {
        base: String,
        calls: Arc<AtomicUsize>,
        release: Arc<Notify>,
        task: tokio::task::JoinHandle<()>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    impl Fixture {
        async fn new() -> Self {
            let calls = Arc::new(AtomicUsize::new(0));
            let release = Arc::new(Notify::new());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}/bili", listener.local_addr().unwrap());
            let app = Router::new().route("/bili", get({
                let calls = calls.clone();
                let release = release.clone();
                move |Query(query): Query<HashMap<String, String>>, headers: HeaderMap| {
                    let calls = calls.clone();
                    let release = release.clone();
                    async move {
                        assert!(!headers.contains_key("cookie"));
                        assert!(!headers.contains_key("authorization"));
                        calls.fetch_add(1, Ordering::SeqCst);
                        if query["oid"] == "2" { release.notified().await; }
                        if query["oid"] == "3" {
                            return (StatusCode::BAD_GATEWAY, "private-upstream-body").into_response();
                        }
                        format!("<i><d p=\"0,1,25,16777215\">弹幕{}</d><d p=\"1,5,25,65535\">顶部</d><d p=\"2,4,25,65535\">底部</d></i>", query["oid"]).into_response()
                    }
                }
            }));
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            Self {
                base,
                calls,
                release,
                task,
            }
        }
        fn build(&self, oid: u64, enabled: bool) -> (tempfile::TempDir, VirtualDom, Ui, Titles) {
            let source = json!({"danmaku":format!("{}?oid={oid}", self.base)});
            let (folder, dom, ui, mutations) = test_support::build_with_services(
                harness,
                |store| {
                    store
                        .save_settings(
                            &json!({"fixtureSource":source,"danmaku":{"enabled":enabled}}),
                        )
                        .unwrap();
                },
                |services| {
                    let mut options = SourceDanmakuOptions::default();
                    options.endpoints.bilibili = url::Url::parse(&self.base).unwrap();
                    services.source_danmaku = SourceDanmaku::with_options(options).unwrap();
                },
            );
            let mut titles = Titles::default();
            titles.record(mutations);
            (folder, dom, ui, titles)
        }
    }
    fn harness() -> Element {
        let ui = test_support::provide_ui();
        let session = use_signal(String::new);
        rsx! { DanmakuPanel { title: "测试影片", danmaku:ui.results, session, source:ui.settings.read()["fixtureSource"].clone() } }
    }
    #[derive(Default)]
    struct Titles(HashMap<String, ElementId>);
    impl Titles {
        fn record(&mut self, mutations: dioxus::core::Mutations) {
            for mutation in mutations.edits {
                if let Mutation::SetAttribute {
                    name: "title",
                    value: AttributeValue::Text(title),
                    id,
                    ..
                } = mutation
                {
                    self.0.insert(title, id);
                }
            }
        }
        fn click(&self, dom: &VirtualDom, title: &str) {
            dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
            let id = *self
                .0
                .get(title)
                .unwrap_or_else(|| panic!("找不到按钮 {title}"));
            let event = Event::new(
                Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default()))
                    as Rc<dyn Any>,
                true,
            );
            dom.runtime().handle_event("click", event, id);
        }
    }
    async fn settle(dom: &mut VirtualDom, titles: &mut Titles, ready: impl Fn() -> bool) {
        for _ in 0..100 {
            titles.record(dom.render_immediate_to_vec());
            if ready() {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(10), dom.wait_for_work()).await;
        }
        panic!("界面未完成异步工作：{}", test_support::rendered(dom).text);
    }
    #[tokio::test]
    async fn native_bili_metadata_loads_three_modes_without_a_manual_search() {
        let fixture = Fixture::new().await;
        let (_folder, mut dom, ui, mut titles) = fixture.build(1, true);
        settle(&mut dom, &mut titles, || ui.results.peek().len() == 3).await;
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        assert_eq!(ui.results.peek()[0]["text"], "弹幕1");
        assert_eq!(
            ui.results
                .peek()
                .iter()
                .map(|v| v["mode"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
        assert!(test_support::rendered(&dom).text.contains("源弹幕已获取"));
    }
    #[tokio::test]
    async fn clearing_during_source_loading_cancels_and_rejects_the_late_result() {
        let fixture = Fixture::new().await;
        let (_folder, mut dom, ui, mut titles) = fixture.build(2, true);
        settle(&mut dom, &mut titles, || {
            fixture.calls.load(Ordering::SeqCst) == 1
        })
        .await;
        titles.click(&dom, "停止源弹幕自动加载");
        titles.record(dom.render_immediate_to_vec());
        fixture.release.notify_one();
        for _ in 0..8 {
            let _ = tokio::time::timeout(Duration::from_millis(10), dom.wait_for_work()).await;
            titles.record(dom.render_immediate_to_vec());
        }
        assert!(ui.results.peek().is_empty());
        assert!(test_support::rendered(&dom).text.contains("已清空弹幕"));
    }
    #[tokio::test]
    async fn changed_source_rejects_old_comments_and_disabled_online_never_requests() {
        let fixture = Fixture::new().await;
        let (_folder, mut dom, mut ui, mut titles) = fixture.build(2, true);
        settle(&mut dom, &mut titles, || {
            fixture.calls.load(Ordering::SeqCst) == 1
        })
        .await;
        dom.in_runtime(|| {
            ui.settings.write()["fixtureSource"] =
                json!({"danmaku":format!("{}?oid=1", fixture.base)})
        });
        settle(&mut dom, &mut titles, || ui.results.peek().len() == 3).await;
        fixture.release.notify_one();
        for _ in 0..8 {
            let _ = tokio::time::timeout(Duration::from_millis(10), dom.wait_for_work()).await;
            titles.record(dom.render_immediate_to_vec());
        }
        assert_eq!(ui.results.peek()[0]["text"], "弹幕1");
        let (_folder2, mut disabled, ui2, mut titles2) = fixture.build(1, false);
        for _ in 0..8 {
            let _ = tokio::time::timeout(Duration::from_millis(10), disabled.wait_for_work()).await;
            titles2.record(disabled.render_immediate_to_vec());
        }
        assert!(ui2.results.peek().is_empty());
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    }
    #[tokio::test]
    async fn source_error_is_visible_without_disclosing_upstream_body() {
        let fixture = Fixture::new().await;
        let (_folder, mut dom, ui, mut titles) = fixture.build(3, true);
        settle(&mut dom, &mut titles, || {
            fixture.calls.load(Ordering::SeqCst) == 1
        })
        .await;
        for _ in 0..8 {
            let _ = tokio::time::timeout(Duration::from_millis(10), dom.wait_for_work()).await;
            titles.record(dom.render_immediate_to_vec());
        }
        let text = test_support::rendered(&dom).text;
        assert!(text.contains("源弹幕加载失败"), "{text}");
        assert!(!text.contains("private-upstream-body"));
        assert!(ui.results.peek().is_empty());
    }
}
