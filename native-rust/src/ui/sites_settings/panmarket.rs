use super::*;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn market_site(ui: Ui, key: &str) -> Result<Value> {
    let site = ui.backend().sources.site(key)?;
    anyhow::ensure!(
        site["spiderClass"] == "com.github.catvod.spider.PanMarket",
        "此源不是原生网盘文件目录"
    );
    Ok(site)
}

#[component]
pub(in crate::ui) fn PanMarketPanel(site_key: String, entry: String) -> Element {
    let ui = use_context::<Ui>();
    let mut current = use_signal(|| entry);
    let mut parents = use_signal(Vec::<String>::new);
    let mut downloading = use_signal(|| false);
    let mut progress = use_signal(|| json!({"list":[]}));
    let mut completed = use_signal(|| None::<Value>);
    let mut failure = use_signal(|| None::<String>);
    let mut cancelled = use_signal(|| false);
    let mut active = use_signal(|| None::<CancellationToken>);
    let lifetime = use_hook(CancellationToken::new);
    let cleanup = lifetime.clone();
    use_drop(move || cleanup.cancel());
    let key = site_key.clone();
    let load_lifetime = lifetime.clone();
    let mut detail = use_resource(move || {
        let key = key.clone();
        let id = current();
        let cancel = load_lifetime.child_token();
        async move {
            let requested_id = id.clone();
            let _guard = cancel.clone().drop_guard();
            let result = async {
                let site = market_site(ui, &key)?;
                let (method, params) = if id.starts_with("download|") {
                    ("detail", json!({"ids":[id]}))
                } else {
                    (
                        "category",
                        json!({"tid":id,"pg":"1","filter":true,"extend":{}}),
                    )
                };
                ui.backend()
                    .catalogue
                    .spider
                    .call(&site, method, params, 120.0, &cancel)
                    .await
            }
            .await;
            (
                requested_id,
                result.map_err(|error: anyhow::Error| format!("{error:#}")),
            )
        }
    });
    let current_id = current();
    let file = current_id.starts_with("download|");
    let result = if detail.state().cloned() == UseResourceState::Ready {
        detail
            .read()
            .as_ref()
            .filter(|(id, _)| id == &current_id)
            .map(|(_, result)| result.clone())
    } else {
        None
    };
    let loaded = matches!(&result, Some(Ok(_)));
    let rows = result
        .as_ref()
        .and_then(|result| result.as_ref().ok())
        .map(|result| array(&result["list"]))
        .unwrap_or_default();
    let current_name = rows
        .first()
        .map(|row| s(row, "vod_name"))
        .unwrap_or_default();
    let back_title = if parents.read().is_empty() {
        "返回上一页面"
    } else {
        "返回网盘上层目录"
    };
    rsx! {
        div {class:"page",
            div {class:"page-head", div {class:"page-title","网盘文件"}
                button {class:"btn",title:"{back_title}",disabled:downloading(),onclick:move |_| {
                    let parent=parents.write().pop();
                    if let Some(parent)=parent {current.set(parent);completed.set(None);failure.set(None);cancelled.set(false);} else {ui.go(ui.origin.peek().clone());}
                },if parents.read().is_empty(){"返回"}else{"返回上层"}}
            }
            p {class:"field-hint","文件由 Rust 列出并下载到当前数据目录。下载需要对应网盘账号授权；此页面保存文件并检查完整性。"}
            if result.is_none() { Loading {text:"正在读取网盘文件…"} }
            if let Some(Err(error))=result {div {class:"banner banner-danger",role:"alert",
                div {class:"grow","{error}"}
                button {class:"btn",title:"重试读取网盘文件",onclick:move |_|detail.restart(),"重试读取"}
            }}
            if file {
                for row in rows {div {class:"panel panel-body-pad",
                    h2 {{s(&row,"vod_name")}}
                    p {{s(&row,"vod_remarks")}}
                    p {{s(&row,"vod_content")}}
                }}
                button {class:"btn btn-primary",title:"下载并校验：{current_name}",disabled:downloading()||!loaded,onclick:move |_| {
                    if downloading()||!loaded{return;}
                    let Some(site)=ui.report(market_site(ui,&site_key)) else {return;};
                    let id=current.peek().clone();
                    let cancel=lifetime.child_token();
                    let component=lifetime.clone();
                    active.set(Some(cancel.clone()));downloading.set(true);completed.set(None);failure.set(None);cancelled.set(false);progress.set(json!({"list":[]}));
                    spawn(async move {
                        let _guard=cancel.clone().drop_guard();
                        let stop=cancel.child_token();
                        let backend=ui.backend();
                        let operation=async {
                            let result=backend.catalogue.spider.call(&site,"action",json!({"action":id}),300.0,&cancel).await;
                            stop.cancel();result
                        };
                        let poll=async {
                            let mut tick=tokio::time::interval(Duration::from_millis(500));
                            loop {
                                tokio::select! {biased;_=stop.cancelled()=>break,_=tick.tick()=>{}}
                                let result=backend.catalogue.spider.call(&site,"action",json!({"action":"downloads"}),10.0,&stop).await;
                                if stop.is_cancelled(){break;}
                                match result {Ok(value)=>progress.set(value),Err(error)=>{ui.notify(format!("读取下载进度失败：{error:#}"),"warn");break;}}
                            }
                        };
                        let (result,())=tokio::join!(operation,poll);
                        if component.is_cancelled(){return;}
                        active.set(None);downloading.set(false);
                        match result {
                            Ok(value) if value["ok"]==true && value["status"]=="completed"=>{completed.set(Some(value));ui.notify("下载完成，文件校验已通过","success");}
                            Ok(value)=>{let message=s(&value,"message");let message=if message.is_empty(){"文件下载未完成，请重试".to_owned()}else{message};failure.set(Some(message.clone()));ui.notify(message,"warn");}
                            Err(_) if cancel.is_cancelled()=>{cancelled.set(true);ui.notify("下载已取消","info");}
                            Err(error)=>{let message=format!("{error:#}");failure.set(Some(message.clone()));ui.notify(message,"danger");}
                        }
                    });
                },if downloading(){"正在下载…"}else if failure.read().is_some(){"重试下载并校验文件"}else{"下载并校验文件"}}
                if downloading() {button {class:"btn",title:"取消下载：{current_name}",onclick:move |_|{if let Some(cancel)=active.peek().as_ref(){cancel.cancel();}},"取消下载"}}
                if let Some(error)=failure() {div {class:"banner banner-danger",role:"alert","{error}"}}
                if cancelled() {div {class:"banner banner-info",role:"status","下载已取消，可重新下载。"}}
            } else {
                if loaded && rows.is_empty() {div {class:"field-hint","当前目录没有文件"}}
                div {class:"panel",
                    for row in rows {
                        {
                            let id=s(&row,"vod_id");
                            rsx! {button {
                                class:"list-row",
                                title:format!("打开{}",s(&row,"vod_name")),
                                onclick:move |_| {
                                    if parents.peek().len()>=64 {ui.notify("目录层级超过预算","danger");return;}
                                    parents.write().push(current.peek().clone());current.set(id.clone());completed.set(None);failure.set(None);cancelled.set(false);
                                },
                                div {class:"grow",
                                    div {class:"list-row-title",{s(&row,"vod_name")}}
                                    div {class:"list-row-sub",{s(&row,"vod_remarks")}}
                                }
                            }}
                        }
                    }
                }
            }
            if downloading() {div {class:"panel panel-body-pad",role:"status","aria-live":"polite",for record in array(&progress()["list"]) {
                div {class:"list-row",div {class:"grow",div {class:"list-row-title",{s(&record,"name")}}
                    div {class:"list-row-sub",{format!("{} · {} / {} 字节",s(&record,"status"),s(&record,"bytes"),record["total"].as_u64().map(|size|size.to_string()).unwrap_or_else(||"未知".into()))}}
                }}
            }}}
            if let Some(value)=completed() {div {class:"panel panel-body-pad",
                div {class:"list-row-title",{s(&value["download"],"name")}}
                p {{format!("{} 字节 · SHA-256 {}",s(&value["download"],"size"),s(&value["download"],"sha256"))}}
                p {class:"field-hint","文件已保存，应用未安装或执行该文件。"}
                button {class:"btn",onclick:move |_|{ui.report(crate::ui::desktop::open_path(&ui.backend().store.root.join("downloads").join("panmarket")));},"打开下载目录"}
            }}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        accounts::{Accounts, Provider},
        ui::test_support,
    };
    use axum::{
        Router,
        body::{Body, Bytes},
        http::{HeaderMap, Uri},
        response::IntoResponse,
        routing::any,
    };
    use dioxus::{
        core::{AttributeValue, DynamicNode, ElementId, Mutation, TemplateAttribute, TemplateNode},
        html::{PlatformEventData, SerializedMouseData},
    };
    use std::{
        any::Any,
        collections::HashMap,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    struct Fixture {
        base: String,
        calls: Arc<Mutex<Vec<String>>>,
        fail_listing: Arc<AtomicBool>,
        fail_download: Arc<AtomicBool>,
        block_listing: Arc<AtomicBool>,
        release: Arc<tokio::sync::Notify>,
        task: tokio::task::JoinHandle<()>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.release.notify_waiters();
            self.task.abort();
        }
    }
    impl Fixture {
        async fn new(slow: bool) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let calls = Arc::new(Mutex::new(Vec::new()));
            let fail_listing = Arc::new(AtomicBool::new(false));
            let fail_download = Arc::new(AtomicBool::new(false));
            let block_listing = Arc::new(AtomicBool::new(false));
            let release = Arc::new(tokio::sync::Notify::new());
            let app = Router::new().fallback(any({
                let calls = calls.clone();
                let release = release.clone();
                let base = base.clone();
                let fail_listing = fail_listing.clone();
                let fail_download = fail_download.clone();
                let block_listing = block_listing.clone();
                move |uri: Uri, _headers: HeaderMap, _body: Bytes| {
                    let calls = calls.clone();
                    let release = release.clone();
                    let base = base.clone();
                    let fail_listing = fail_listing.clone();
                    let fail_download = fail_download.clone();
                    let block_listing = block_listing.clone();
                    async move {
                        calls.lock().unwrap().push(uri.path().into());
                        let query = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).collect::<HashMap<_,_>>();
                        let data = match uri.path() {
                            "/share/sharepage/token" => json!({"stoken":"private-share-token","expire_time":4_102_444_800_u64}),
                            "/share/sharepage/detail" => {
                                if fail_listing.load(Ordering::SeqCst) {
                                    return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                                }
                                if block_listing.load(Ordering::SeqCst) && query.get("pdir_fid").is_some_and(|value| value == "folder") {
                                    release.notified().await;
                                }
                                let rows = if query.get("pdir_fid").is_some_and(|v|v=="folder") {
                                    json!([{"fid":"nested","file_name":"子文件.txt","share_fid_token":"private-nested-token","size":5}])
                                } else {
                                    json!([{"fid":"file","file_name":"说明.txt","share_fid_token":"private-file-token","size":5},{"fid":"folder","file_name":"子目录","dir":true}])
                                };
                                return axum::Json(json!({"status":200,"code":0,"metadata":{"_total":rows.as_array().unwrap().len()},"data":{"list":rows}})).into_response();
                            }
                            "/file/sort" => json!({"list":[{"fid":"owned-folder","file_name":"CrayonShinChan","dir":true}]}),
                            "/file" => json!({"fid":"owned-folder"}),
                            "/share/sharepage/save" => json!({"task_id":"task"}),
                            "/task" => json!({"status":2,"save_as":{"save_as_top_fids":["owned-file"]}}),
                            "/file/download" => json!([{"download_url":format!("{base}/download/file")}]),
                            "/download/file" => {
                                if fail_download.load(Ordering::SeqCst) {
                                    return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                                }
                                let body = if slow {
                                    Body::from_stream(futures_util::stream::unfold(0, move |index| {
                                        let release = release.clone();
                                        async move {
                                            match index {
                                                0 => Some((Ok::<_, std::io::Error>(Bytes::from_static(b"he")), 1)),
                                                1 => { release.notified().await; Some((Ok(Bytes::from_static(b"llo")), 2)) },
                                                _ => None,
                                            }
                                        }
                                    }))
                                } else { Body::from("hello") };
                                return axum::response::Response::builder().header("content-length",5).body(body).unwrap();
                            }
                            _ => return (axum::http::StatusCode::NOT_FOUND,"fixture endpoint missing").into_response(),
                        };
                        axum::Json(json!({"status":200,"code":0,"data":data})).into_response()
                    }
                }
            }));
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            Self {
                base,
                calls,
                fail_listing,
                fail_download,
                block_listing,
                release,
                task,
            }
        }
        fn build(&self) -> (tempfile::TempDir, VirtualDom, Ui, Titles) {
            let (folder, dom, ui, mutations) = test_support::build_with_services(
                Root,
                |store| {
                    store.allow_loopback_account_origin(&self.base).unwrap();
                    let sources =
                        crate::sources::Sources::new(Arc::new(Store::open(&store.root).unwrap()))
                            .unwrap();
                    let site = sources.add_local(&json!({"name":"文件市场夹具","api":"csp_PanMarket","ext":{"categories":[]},"native":{"quarkBaseUrl":format!("{}/",self.base)}})).unwrap();
                    assert!(site["unsupported"].is_null(), "{site}");
                    store
                        .save_settings(&json!({"fixtureMarketKey":site["key"]}))
                        .unwrap();
                    Accounts::new(Arc::new(Store::open(&store.root).unwrap()))
                        .set_primary(Provider::Quark, "__pus=private-account")
                        .unwrap();
                },
                |_| {},
            );
            let mut titles = Titles::default();
            titles.record(mutations);
            (folder, dom, ui, titles)
        }
        fn downloaded(&self) -> bool {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .any(|path| path == "/download/file")
        }
    }
    #[allow(non_snake_case)]
    fn Root() -> Element {
        let ui = test_support::provide_ui();
        if ui.settings.read()["fixtureMarketHidden"] == true {
            rsx! { div { "已离开文件页" } }
        } else {
            let key = s(&ui.settings.read(), "fixtureMarketKey");
            rsx! { PanMarketPanel {site_key:key,entry:"dir|quark|share|0|文件"} }
        }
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
            let id = self
                .0
                .get(title)
                .copied()
                .or_else(|| Self::static_title(dom.base_scope().root_node(), dom, title))
                .unwrap_or_else(|| panic!("找不到按钮{title}；已有{:?}", self.0.keys()));
            dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
            let event = Event::new(
                Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default()))
                    as Rc<dyn Any>,
                true,
            );
            dom.runtime().handle_event("click", event, id);
        }
        fn static_title(node: &VNode, dom: &VirtualDom, title: &str) -> Option<ElementId> {
            fn element(
                template: &TemplateNode,
                node: &VNode,
                dom: &VirtualDom,
                title: &str,
            ) -> Option<ElementId> {
                let TemplateNode::Element {
                    attrs, children, ..
                } = template
                else {
                    return None;
                };
                // Static attributes live in the template, without SetAttribute mutations.
                if attrs.iter().any(|attribute| {
                    matches!(attribute, TemplateAttribute::Static { name: "title", value, .. } if *value == title)
                }) && let Some(id) = attrs.iter().find_map(|attribute| match attribute {
                        TemplateAttribute::Dynamic { id } => node.mounted_dynamic_attribute(*id, dom),
                        _ => None,
                    })
                {
                    return Some(id);
                }
                children
                    .iter()
                    .find_map(|child| element(child, node, dom, title))
            }
            node.template
                .roots
                .iter()
                .find_map(|template| element(template, node, dom, title))
                .or_else(|| {
                    node.dynamic_nodes
                        .iter()
                        .enumerate()
                        .find_map(|(index, child)| match child {
                            DynamicNode::Fragment(nodes) => nodes
                                .iter()
                                .find_map(|node| Self::static_title(node, dom, title)),
                            DynamicNode::Component(component) => {
                                component.mounted_scope(index, node, dom).and_then(|scope| {
                                    Self::static_title(scope.root_node(), dom, title)
                                })
                            }
                            _ => None,
                        })
                })
        }
    }
    async fn settle(
        dom: &mut VirtualDom,
        titles: &mut Titles,
        ready: impl Fn(&VirtualDom) -> bool,
    ) {
        for _ in 0..300 {
            titles.record(dom.render_immediate_to_vec());
            if ready(dom) {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(10), dom.wait_for_work()).await;
        }
        panic!(
            "网盘文件页未完成异步工作：{}",
            test_support::rendered(dom).text
        );
    }
    async fn open_file(dom: &mut VirtualDom, titles: &mut Titles) {
        settle(dom, titles, |dom| {
            test_support::rendered(dom).text.contains("说明.txt")
        })
        .await;
        titles.click(dom, "打开说明.txt");
        settle(dom, titles, |dom| {
            let html = dioxus_ssr::render(dom);
            let parsed = scraper::Html::parse_document(&html);
            parsed
                .select(&scraper::Selector::parse("button[title='下载并校验：说明.txt']").unwrap())
                .any(|button| button.value().attr("disabled").is_none())
        })
        .await;
    }

    #[tokio::test]
    async fn directories_navigate_back_and_file_details_never_start_a_download() {
        let fixture = Fixture::new(false).await;
        let (_folder, mut dom, ui, mut titles) = fixture.build();
        settle(&mut dom, &mut titles, |dom| {
            test_support::rendered(dom).text.contains("说明.txt")
        })
        .await;
        titles.click(&dom, "打开子目录");
        settle(&mut dom, &mut titles, |dom| {
            test_support::rendered(dom).text.contains("子文件.txt")
        })
        .await;
        titles.click(&dom, "返回网盘上层目录");
        open_file(&mut dom, &mut titles).await;
        assert!(!fixture.downloaded());
        assert!(!ui.backend().store.root.join("downloads").exists());
        let rendered = test_support::rendered(&dom);
        assert!(!format!("{}{}", rendered.text, rendered.attributes).contains("private-"));
    }

    #[tokio::test]
    async fn explicit_download_click_saves_the_checked_file_and_shows_its_hash() {
        let fixture = Fixture::new(false).await;
        let (_folder, mut dom, ui, mut titles) = fixture.build();
        open_file(&mut dom, &mut titles).await;
        assert!(!fixture.downloaded());
        titles.click(&dom, "下载并校验：说明.txt");
        settle(&mut dom, &mut titles, |dom| {
            test_support::rendered(dom).text.contains("SHA-256")
        })
        .await;
        let text = test_support::rendered(&dom).text;
        assert!(text.contains("5 字节"), "{text}");
        assert!(
            text.contains("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"),
            "{text}"
        );
        let files = std::fs::read_dir(ui.backend().store.root.join("downloads/panmarket"))
            .unwrap()
            .map(|row| row.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].extension().unwrap(), "txt");
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"hello");
        assert!(!text.contains(&ui.backend().store.root.display().to_string()));
        assert!(!text.contains("取消下载"));
        assert!(!text.contains("重试下载并校验文件"));
    }

    #[tokio::test]
    async fn directory_load_failure_retries_in_place_without_starting_a_download() {
        let fixture = Fixture::new(false).await;
        fixture.fail_listing.store(true, Ordering::SeqCst);
        let (_folder, mut dom, ui, mut titles) = fixture.build();
        settle(&mut dom, &mut titles, |dom| {
            test_support::rendered(dom).text.contains("重试读取")
        })
        .await;
        assert!(!fixture.downloaded());
        fixture.fail_listing.store(false, Ordering::SeqCst);
        titles.click(&dom, "重试读取网盘文件");
        open_file(&mut dom, &mut titles).await;
        assert!(!fixture.downloaded());
        assert!(!ui.backend().store.root.join("downloads").exists());
        assert!(!test_support::rendered(&dom).text.contains("重试读取"));
    }

    #[tokio::test]
    async fn opening_a_pending_directory_hides_previous_rows_until_its_own_result_arrives() {
        let fixture = Fixture::new(false).await;
        let (_folder, mut dom, _ui, mut titles) = fixture.build();
        settle(&mut dom, &mut titles, |dom| {
            test_support::rendered(dom).text.contains("说明.txt")
        })
        .await;
        fixture.block_listing.store(true, Ordering::SeqCst);
        titles.click(&dom, "打开子目录");
        settle(&mut dom, &mut titles, |dom| {
            test_support::rendered(dom)
                .text
                .contains("正在读取网盘文件")
                && fixture
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|path| *path == "/share/sharepage/detail")
                    .count()
                    >= 2
        })
        .await;
        let text = test_support::rendered(&dom).text;
        assert!(!text.contains("说明.txt"), "{text}");
        assert!(!text.contains("子目录"), "{text}");
        assert!(!fixture.downloaded());
        fixture.release.notify_one();
        settle(&mut dom, &mut titles, |dom| {
            test_support::rendered(dom).text.contains("子文件.txt")
        })
        .await;
        assert!(
            !test_support::rendered(&dom)
                .text
                .contains("正在读取网盘文件")
        );
    }

    #[tokio::test]
    async fn failed_download_stays_visible_and_explicit_retry_completes_without_stale_failure() {
        let fixture = Fixture::new(false).await;
        let (_folder, mut dom, ui, mut titles) = fixture.build();
        open_file(&mut dom, &mut titles).await;
        fixture.fail_download.store(true, Ordering::SeqCst);
        titles.click(&dom, "下载并校验：说明.txt");
        settle(&mut dom, &mut titles, |dom| {
            test_support::rendered(dom)
                .text
                .contains("重试下载并校验文件")
        })
        .await;
        let rendered = test_support::rendered(&dom);
        assert!(rendered.text.contains("PanMarket 下载或文件校验失败"));
        assert!(!rendered.text.contains("取消下载"));
        assert!(!format!("{}{}", rendered.text, rendered.attributes).contains("private-"));
        assert!(
            std::fs::read_dir(ui.backend().store.root.join("downloads/panmarket"))
                .unwrap()
                .next()
                .is_none()
        );
        fixture.fail_download.store(false, Ordering::SeqCst);
        titles.click(&dom, "下载并校验：说明.txt");
        settle(&mut dom, &mut titles, |dom| {
            test_support::rendered(dom).text.contains("SHA-256")
        })
        .await;
        let text = test_support::rendered(&dom).text;
        assert!(text.contains("5 字节"));
        assert!(!text.contains("重试下载并校验文件"));
        assert!(!text.contains("PanMarket 下载或文件校验失败"));
        assert_eq!(
            std::fs::read_dir(ui.backend().store.root.join("downloads/panmarket"))
                .unwrap()
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn cancel_and_leaving_the_page_stop_the_download_and_remove_partial_files() {
        for leave in [false, true] {
            let fixture = Fixture::new(true).await;
            let (_folder, mut dom, mut ui, mut titles) = fixture.build();
            open_file(&mut dom, &mut titles).await;
            titles.click(&dom, "下载并校验：说明.txt");
            settle(&mut dom, &mut titles, |dom| {
                fixture.downloaded() && test_support::rendered(dom).text.contains("2 / 5 字节")
            })
            .await;
            if leave {
                dom.in_runtime(|| ui.settings.write()["fixtureMarketHidden"] = json!(true));
            } else {
                titles.click(&dom, "取消下载：说明.txt");
            }
            settle(&mut dom, &mut titles, |_| {
                let path = ui.backend().store.root.join("downloads/panmarket");
                path.exists() && std::fs::read_dir(path).unwrap().next().is_none()
            })
            .await;
            assert!(
                !std::fs::read_dir(ui.backend().store.root.join("downloads/panmarket"))
                    .unwrap()
                    .any(|entry| entry
                        .unwrap()
                        .path()
                        .extension()
                        .is_some_and(|v| v == "part"))
            );
            if leave {
                assert!(test_support::rendered(&dom).text.contains("已离开文件页"));
            } else {
                settle(&mut dom, &mut titles, |dom| {
                    test_support::rendered(dom)
                        .text
                        .contains("下载已取消，可重新下载。")
                })
                .await;
                assert!(!test_support::rendered(&dom).text.contains("取消下载"));
            }
        }
    }
}
