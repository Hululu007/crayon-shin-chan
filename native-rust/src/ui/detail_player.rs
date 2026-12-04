use super::*;
use crate::{dedupe, media};
mod ai_summary;
use ai_summary::AiSummary;
use tokio_util::sync::CancellationToken;

fn sources_for(ui: Ui, detail: &Value) -> Vec<Value> {
    let mut out = vec![detail.clone()];
    let mut results = ui.results.read().clone();
    results.extend(ui.browse_results.read().clone());
    let merged = dedupe::merge_results(
        &results,
        "",
        flag(&ui.settings.read()["filterCommentary"], true),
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

#[cfg(test)]
mod tests {
    use super::episode_index_for_source;
    use serde_json::json;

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
}

#[component]
pub(super) fn Detail(site_key: String, vod_id: String) -> Element {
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
    let mut session = use_signal(String::new);
    let danmaku = use_signal(Vec::<Value>::new);
    let cancel = use_hook(CancellationToken::new);
    let cleanup = cancel.clone();
    use_drop(move || cleanup.cancel());
    let resolved = use_resource(move || {
        let detail = detail2.clone();
        let line = line2.clone();
        let raw = raw2.clone();
        let cancel = cancel.clone();
        let _ = *retry.read();
        async move {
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
    let result = resolved.read().clone();
    let address = result
        .as_ref()
        .and_then(|v| v.as_ref().ok())
        .filter(|v| v["ok"] == true)
        .map(|v| s(v, "url"))
        .unwrap_or_default();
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
    let browser = if address.is_empty() {
        raw.clone()
    } else {
        address.clone()
    };
    let title = format!("{} {}", s(&detail, "vod_name"), s(&episode, "name"));
    rsx! {div{class:"page page-player",div{class:"detail-head",button{class:"btn btn-sm",onclick:move|_|ui.go(back.clone()),Icon{name:"chevron-left",size:14}"返回"}span{class:"detail-title-inline",{s(&detail,"vod_name")}}span{class:"text-3 fs-12",{s(&line,"name")}" · "{s(&episode,"name")}}}
        div{class:"player-layout",div{class:"player-main",if !address.is_empty(){PlaybackStage{key:"{address}:{retry}",address:address.clone(),title,entry,onsession:move |_|{},onready:move |id|session.set(id)}}else{div{class:"player-stage",if result.is_none(){div{class:"player-stage-note",span{class:"spin"}"这条线路给的不是直链，正在换播放地址…"}}}}
            if !error.is_empty(){div{class:"banner banner-danger","{error}" button{class:"btn btn-sm",onclick:move|_|retry+=1,"重试"}}}
            DanmakuPanel{title:s(&detail,"vod_name"),danmaku,session}
            div{class:"player-bar",button{class:"btn btn-sm",disabled:ep_index==0,onclick:move|_|ui.go(prev.clone()),Icon{name:"chevron-left",size:13}"上一集"}button{class:"btn btn-sm",disabled:ep_index+1>=episodes.len(),onclick:move|_|ui.go(next.clone()),"下一集" Icon{name:"chevron-right",size:13}}span{class:"grow"}button{class:"btn btn-sm",disabled:clipboard.is_empty(),onclick:move|_|{let text=clipboard.clone();spawn(async move{copy(ui,&text).await;});},Icon{name:"link",size:13}"复制地址"}}
            button{class:"player-url mono",title:browser.clone(),onclick:move|_|{ui.report(opener::open(&browser).map_err(anyhow::Error::from));},span{class:"player-url-text","{raw}"}span{class:"player-url-go",Icon{name:"external",size:12}"浏览器打开"}}
            AiSummary{input}
        }aside{class:"player-side",div{class:"player-side-head",Poster{src:s(&detail,"vod_pic"),name:s(&detail,"vod_name"),class:"poster-side"}div{div{class:"player-side-title",{s(&detail,"vod_name")}}div{class:"text-3 fs-12",{s(&line,"name")}}div{class:"text-3 fs-12","第 {ep_index+1} / {episodes.len()} 集"}}}
            div{class:"player-sources",div{class:"player-side-label","片源"}div{class:"source-chips",for source in alternatives{SourceItem{source,current_key:s(&detail,"siteKey"),current_id:s(&detail,"vod_id"),playing:true,episode_name:s(&episode,"name"),episode_index:ep_index}}}button{class:"btn btn-sm",onclick:move|_|{let name=s(&detail,"vod_name");spawn(async move{let svc=ui.backend();if let Some(result)=ui.report(svc.catalogue.search(&name,json!({}),None).await){ui.results.set(array(&result["results"]));}});},Icon{name:"search",size:13}"找其它片源"}}
            div{class:"chips",for (index,item) in array(&detail["lines"]).iter().enumerate(){EpisodeButton{episode:item.clone(),page:Page::Player(s(&detail,"siteKey"),s(&detail,"vod_id"),index,ep_index.min(array(&item["episodes"]).len().saturating_sub(1))),active:index==line_index}}}div{class:"player-episodes",for (index,episode) in episodes.iter().cloned().enumerate(){EpisodeButton{episode,page:Page::Player(s(&detail,"siteKey"),s(&detail,"vod_id"),line_index,index),active:index==ep_index}}}
        }}
    }}
}

#[component]
fn DanmakuPanel(
    title: String,
    mut danmaku: Signal<Vec<Value>>,
    session: Signal<String>,
) -> Element {
    let ui = use_context::<Ui>();
    let mut keyword = use_signal(|| title);
    let mut candidates = use_signal(Vec::<Value>::new);
    let mut episodes = use_signal(Vec::<Value>::new);
    let mut status = use_signal(String::new);
    let mut origin = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut load_revision = use_signal(|| 0u64);
    let cancel = use_hook(move || ui.backend().shutdown.child_token());
    let cleanup = cancel.clone();
    use_drop(move || cleanup.cancel());
    use_effect(move || {
        let revision = (*load_revision.peek()).wrapping_add(1);
        load_revision.set(revision);
        let current = session.read().clone();
        let items = danmaku.read().clone();
        let pending_status = status.peek().clone();
        if !current.is_empty() {
            spawn(async move {
                let result = document::eval(&format!(
                    "return await window.__crayonSetDanmaku({},{});",
                    json!(current),
                    json!(items)
                ))
                .join::<bool>()
                .await;
                if *load_revision.peek() != revision
                    || *session.peek() != current
                    || *danmaku.peek() != items
                    || *status.peek() != pending_status
                {
                    return;
                }
                match result {
                    Ok(true) if !items.is_empty() => {
                        status.set(format!("已加载{}（{} 条）", origin.peek(), items.len()))
                    }
                    Ok(true) if !origin.peek().is_empty() => {
                        status.set("这个剧集没有可用弹幕".into())
                    }
                    Ok(true) if status.peek().as_str() == "正在清空弹幕…" => {
                        status.set("已清空弹幕".into())
                    }
                    Ok(true) => {}
                    _ => status.set("弹幕加载失败，请重新导入或选择剧集".into()),
                }
            });
        }
    });
    let import_cancel = cancel.clone();
    let import = move |_| {
        if *busy.peek() {
            return;
        }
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
    rsx! {
        div { class: "danmaku-panel",
            div { class: "section-head",
                div { class: "section-title", "弹幕" }
                div { class: "hstack",
                    button { class: "btn btn-sm", disabled: *busy.read(), onclick: import, "导入 XML" }
                    button { class: "btn btn-sm", disabled: *busy.read() || danmaku.read().is_empty(), onclick: move |_| { danmaku.set(Vec::new()); origin.set(String::new()); status.set(if session.peek().is_empty() { "已清空弹幕" } else { "正在清空弹幕…" }.into()); }, "清空" }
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
