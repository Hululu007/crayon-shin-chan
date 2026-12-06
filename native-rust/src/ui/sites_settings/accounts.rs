use super::*;
use crate::accounts::{Accounts, Provider};

fn authorization_index(value: &Value) -> anyhow::Result<usize> {
    let Some(provider) = value.get("provider") else {
        return Ok(0);
    };
    Provider::ALL
        .iter()
        .position(|candidate| Some(candidate.key()) == provider.as_str())
        .ok_or_else(|| anyhow::anyhow!("授权服务无效"))
}

#[component]
pub(in crate::ui) fn SourceAccountAction(site_key: String, action: String) -> Element {
    use tokio_util::sync::CancellationToken;
    let mut ui = use_context::<Ui>();
    let mut busy = use_signal(|| false);
    let lifetime = use_hook(CancellationToken::new);
    let cleanup = lifetime.clone();
    use_drop(move || cleanup.cancel());
    let title = match action.as_str() {
        "addAli" => "设置阿里云盘授权",
        "addQuark" => "设置夸克授权",
        "addUc" | "addUcTv" => "设置 UC 授权",
        "addBaidu" => "设置百度授权",
        "addGuangya" => "设置光鸭授权",
        "addBili" => "设置哔哩哔哩授权",
        "addPanInput" => "推送网盘授权",
        "copyquark" => "复制夸克凭据",
        "delAli" | "delQuark" | "delUc" | "delBili" | "delGuangya" | "delBaidu" => "清除本地授权",
        "startgo" | "startso" | "noneed" => "查看 Rust 原生服务状态",
        _ => "账号操作",
    };
    rsx! {div {class:"page",
        div {class:"page-head",div {class:"page-title","{title}"}}
        div {class:"panel panel-body-pad",
            p {class:"field-hint","账号操作由 Rust 执行。点击执行后，授权操作会打开设置中的账号面板。"}
            button {class:"btn btn-primary",disabled:busy(),onclick:move|_| {
                if busy(){return;}
                let action=action.clone();let key=site_key.clone();let cancel=lifetime.child_token();busy.set(true);
                spawn(async move {
                    let _guard=cancel.clone().drop_guard();
                    if (action.starts_with("del")||action=="copyquark") && !confirm(if action=="copyquark" {"授权凭据属于敏感信息。确定复制到系统剪贴板？"} else {"确定清除该服务的本地账号授权？正在播放的旧媒体会失效。"}).await {busy.set(false);return;}
                    if cancel.is_cancelled(){return;}
                    let backend=ui.backend();
                    let result=async {
                        let site=backend.sources.site(&key)?;
                        anyhow::ensure!(site["spiderClass"]=="com.github.catvod.spider.Config","此源不能执行账号操作");
                        backend.catalogue.spider.call(&site,"action",json!({"action":action}),30.0,&cancel).await
                    }.await;
                    if cancel.is_cancelled(){return;}
                    busy.set(false);
                    let Some(result)=ui.report(result) else {return;};
                    match result["uiAction"]["kind"].as_str() {
                        Some("authorizeAccount")=>{
                            if let Some(index)=ui.report(authorization_index(&result["uiAction"])) {ui.account_provider.set(index);ui.go(Page::Settings);}
                        }
                        Some("copyAccountCredential") if result["uiAction"]["provider"]=="quark"=>{
                            let credentials=Accounts::new(backend.store.clone()).credentials(Provider::Quark);
                            if let Some(credentials)=ui.report(credentials) {
                                if let Some(cookie)=credentials["cookie"].as_str().filter(|cookie|!cookie.is_empty()) {copy(ui,cookie).await;}
                                else {ui.notify("尚未设置夸克授权","warn");}
                            }
                        }
                        Some(_)=>ui.notify("账号动作无效","danger"),
                        None=>ui.notify(if result["cleared"].is_string(){"本地授权已清除".to_owned()}else{s(&result,"message")},"success"),
                    }
                });
            },if busy(){"正在执行…"}else{"执行操作"}}
            button {class:"btn",onclick:move|_|ui.go(ui.origin.peek().clone()),"返回"}
        }
    }}
}

#[component]
pub(super) fn CloudAccountSettings() -> Element {
    let ui = use_context::<Ui>();
    let mut selected = ui.account_provider;
    let mut draft = use_signal(String::new);
    let mut revision = use_signal(|| 0_u64);
    let _revision = *revision.read();
    let accounts = Accounts::new(ui.backend().store.clone());
    let (statuses, error) = match accounts.statuses() {
        Ok(statuses) => (statuses, None),
        Err(error) => (Vec::new(), Some(format!("{error:#}"))),
    };
    let provider = Provider::ALL
        .get(*selected.read())
        .copied()
        .unwrap_or(Provider::Ali);
    let configured = statuses
        .iter()
        .any(|status| status.provider == provider && status.configured);
    rsx! {
        section { class: "section",
            div { class: "section-head",
                div { class: "section-title", "账号授权" }
                div { class: "section-more", "由 Rust 管理本地凭据" }
            }
            div { class: "panel panel-body-pad",
                if let Some(error) = error { div { class: "banner banner-warn", "{error}" } }
                div { class: "form-row",
                    div { class: "field",
                        label { r#for: "cloud-account-provider", "服务" }
                        select { class: "input", id: "cloud-account-provider", value: "{selected}",
                            onchange: move |event| { if let Ok(index) = event.value().parse::<usize>() && index < Provider::ALL.len() { selected.set(index); draft.set(String::new()); } },
                            for (index, provider) in Provider::ALL.into_iter().enumerate() { option { value: "{index}", "{provider.label()}" } }
                        }
                    }
                    div { class: "field grow",
                        label { r#for: "cloud-account-secret", if provider == Provider::Ali { "Refresh Token" } else if provider == Provider::Guangya { "Access Token / OAuth JSON" } else if provider == Provider::Pan123 { "Access Token" } else { "Cookie" } }
                        input { class: "input", id: "cloud-account-secret", r#type: "password", autocomplete: "off", value: "{draft}", placeholder: "粘贴你自己的授权凭据", oninput: move |event| draft.set(event.value()) }
                    }
                    button { class: "btn btn-primary", disabled: draft.read().trim().is_empty(),
                        onclick: move |_| {
                            let accounts = Accounts::new(ui.backend().store.clone());
                            if ui.report(accounts.set_primary(provider, draft.peek().trim())).is_some() {
                                draft.set(String::new());
                                revision += 1;
                                ui.notify("账号凭据已保存", "success");
                            }
                        }, "保存"
                    }
                    button { class: "btn btn-danger", disabled: !configured,
                        onclick: move |_| { spawn(async move {
                            if confirm(&format!("清除本地{}授权凭据？", provider.label())).await && ui.report(Accounts::new(ui.backend().store.clone()).clear(provider)).is_some() {
                                draft.set(String::new());
                                revision += 1;
                                ui.notify("本地账号凭据已清除", "success");
                            }
                        }); }, "清除"
                    }
                }
                div { class: "form-row", style: "margin-top:12px",
                    for status in statuses {
                        span { class: if status.configured { "tag tag-success" } else { "tag tag-outline" },
                            "{status.provider.label()}：", if status.configured { "已设置" } else { "未设置" }
                        }
                    }
                }
                div { class: "field-hint", style: "margin-top:12px", "凭据保存在当前数据目录的 cloud-accounts.json，仅供对应 Rust 协议使用。不要分享该文件。已设置只表示本地有记录，服务端有效性与播放能力需另行验证。" }
                if provider == Provider::Guangya { p {class:"field-hint","光鸭支持纯 Access Token 或含 access_token 的 OAuth JSON；可附 refresh_token、token_type、expires_in 和你自己的 client_id。自动刷新需要同一应用的 client_id；不会使用旧程序内置的应用身份。"} }
                if provider == Provider::Pan123 { p {class:"field-hint","123 云盘使用本人官方网页会话的 Bearer Access Token。公开分享支持匿名浏览；切换或清除账号后，之前列举的媒体授权失效，需要重新进入分享。"} }
                if provider == Provider::Ali {
                    AliOfficialAuthorization { key:"ali-authorization-{revision}",onchanged:move |_| revision+=1 }
                }
                PushAccountAuthorization { onchanged:move |_| revision+=1 }
            }
        }
    }
}

#[component]
fn PushAccountAuthorization(onchanged: EventHandler<()>) -> Element {
    use crate::accounts::push_auth::PushAuthorization;
    use std::{net::Ipv4Addr, time::Duration};
    use tokio_util::sync::CancellationToken;
    let ui = use_context::<Ui>();
    let mut bind = use_signal(|| Ipv4Addr::LOCALHOST.to_string());
    let mut busy = use_signal(|| false);
    let mut link = use_signal(|| None::<(String, String)>);
    let mut active = use_signal(|| None::<CancellationToken>);
    let lifetime = use_hook(CancellationToken::new);
    let cleanup = lifetime.clone();
    use_drop(move || cleanup.cancel());
    rsx! {
        div { class:"form-group",style:"margin-top:20px",
            div { class:"section-title","临时推送授权" }
            p { class:"field-hint","开启后，可用本机浏览器或手机扫码提交你自己的阿里、夸克、UC、哔哩哔哩凭据。每次只能提交一个账号，成功、取消或10分钟到期后关闭。局域网使用请填写这台电脑的具体私有 IPv4 地址。" }
            div { class:"form-row",
                div { class:"field grow", label { r#for:"push-authorization-bind","监听 IPv4 地址" }
                    input { class:"input",id:"push-authorization-bind",value:"{bind}",disabled:busy(),autocomplete:"off",oninput:move |event|bind.set(event.value()) }
                }
                button { class:"btn btn-primary",disabled:busy(),onclick:move |_| {
                    let Some(address)=ui.report(bind.peek().trim().parse::<Ipv4Addr>().map_err(|_|anyhow::anyhow!("请填写本机或私有局域网 IPv4 地址"))) else {return;};
                    let cancel=lifetime.child_token();
                    let lifetime=lifetime.clone();
                    active.set(Some(cancel.clone()));link.set(None);busy.set(true);
                    spawn(async move {
                        let _guard=cancel.clone().drop_guard();
                        let result=async {
                            let session=PushAuthorization::begin(ui.backend().store.clone(),address,Duration::from_secs(10*60)).await?;
                            if cancel.is_cancelled() {session.cancel();return session.wait(&cancel).await;}
                            let qr=qrcode::QrCode::new(session.url.as_bytes())?.render::<qrcode::render::svg::Color>().min_dimensions(240,240).build();
                            let qr=format!("data:image/svg+xml;base64,{}",base64::engine::general_purpose::STANDARD.encode(qr.as_bytes()));
                            link.set(Some((session.url.clone(),qr)));
                            session.wait(&cancel).await
                        }.await;
                        if lifetime.is_cancelled(){return;}
                        link.set(None);active.set(None);busy.set(false);
                        match result {
                            Ok(())=>{ui.notify("推送授权已保存，临时监听已关闭","success");onchanged.call(());}
                            Err(_) if cancel.is_cancelled()=>ui.notify("推送授权已取消，临时监听已关闭","info"),
                            Err(error)=>ui.notify(format!("{error:#}"),"danger"),
                        }
                    });
                },if busy(){"等待推送授权…"}else{"开启临时授权"} }
                if busy() { button { class:"btn",onclick:move |_| {if let Some(cancel)=active.peek().as_ref(){cancel.cancel();}},"取消推送授权" } }
            }
            if let Some((url,qr))=link() {
                div { class:"form-row",style:"margin-top:12px",
                    img { src:qr,alt:"临时账号授权二维码",width:"240",height:"240" }
                    div { class:"field grow",
                        label { r#for:"push-authorization-url","一次性授权链接" }
                        input { class:"input",id:"push-authorization-url",value:url.clone(),readonly:true,autocomplete:"off" }
                        p { class:"field-hint","此链接可写入账号授权，请仅在你信任的本机或局域网使用，勿转发。127.0.0.1 仅能由这台电脑访问。" }
                        button { class:"btn",onclick:move |_| {let url=url.clone();spawn(async move {copy(ui,&url).await;});},"复制授权链接" }
                    }
                }
            }
        }
    }
}

#[component]
fn AliOfficialAuthorization(onchanged: EventHandler<()>) -> Element {
    use crate::accounts::ali_oauth::AliOauth;
    use tokio_util::sync::CancellationToken;
    let ui = use_context::<Ui>();
    let configured = Accounts::new(ui.backend().store.clone()).ali_application();
    let mut client_id = use_signal(|| {
        configured
            .as_ref()
            .map(|value| value.client_id.clone())
            .unwrap_or_default()
    });
    let mut redirect_uri = use_signal(|| {
        configured
            .as_ref()
            .map(|value| value.redirect_uri.clone())
            .unwrap_or_default()
    });
    let mut busy = use_signal(|| false);
    let mut active = use_signal(|| None::<CancellationToken>);
    let lifetime = use_hook(CancellationToken::new);
    let cleanup = lifetime.clone();
    use_drop(move || cleanup.cancel());
    let complete = Callback::new(move |result: Result<(), String>| {
        busy.set(false);
        active.set(None);
        match result {
            Ok(()) => {
                ui.notify("阿里官方 Open 授权已保存", "success");
                onchanged.call(());
            }
            Err(error) => ui.notify(error, "danger"),
        }
    });
    rsx! {
        div { class:"form-group",style:"margin-top:20px",
            div { class:"section-title", "阿里官方 Open 授权" }
            p { class:"field-hint", "原画下载需要你自己的阿里云盘开放平台应用。填写应用已登记的回调地址；点击授权后会打开官方页面，Rust 仅在这次授权期间监听本机回调。" }
            if let Err(error)=configured.as_ref() { div { class:"banner banner-danger", "{error}" } }
            div { class:"form-row",
                div { class:"field grow", label { r#for:"ali-official-client-id","应用 clientId" }
                    input { class:"input",id:"ali-official-client-id",value:"{client_id}",disabled:busy(),autocomplete:"off",oninput:move|event|client_id.set(event.value()) }
                }
                div { class:"field grow",label { r#for:"ali-official-redirect","已登记的本机回调" }
                    input { class:"input",id:"ali-official-redirect",value:"{redirect_uri}",disabled:busy(),autocomplete:"off",placeholder:"http://127.0.0.1:端口/路径",oninput:move|event|redirect_uri.set(event.value()) }
                }
            }
            div { class:"form-row",style:"margin-top:12px",
                button { class:"btn",disabled:busy(),onclick:move|_| {
                    if ui.report(Accounts::new(ui.backend().store.clone()).configure_ali_application(client_id.peek().trim(),redirect_uri.peek().trim())).is_some() {
                        ui.notify("官方应用配置已保存","success");onchanged.call(());
                    }
                },"保存应用配置" }
                button { class:"btn btn-primary",disabled:busy()||client_id.read().trim().is_empty()||redirect_uri.read().trim().is_empty(),onclick:move|_| {
                    if ui.report(Accounts::new(ui.backend().store.clone()).configure_ali_application(client_id.peek().trim(),redirect_uri.peek().trim())).is_none(){return;}
                    let cancel=lifetime.child_token();
                    active.set(Some(cancel.clone()));busy.set(true);
                    spawn(async move {
                        let _guard=cancel.clone().drop_guard();
                        let result=async {
                            let oauth=AliOauth::new(ui.backend().store.clone())?;
                            let authorization=oauth.begin(&cancel).await?;
                            crate::ui::desktop::open_authorization(&authorization.url)?;
                            authorization.wait(&cancel).await
                        }.await.map_err(|error:anyhow::Error|format!("{error:#}"));
                        complete.call(result);
                    });
                }, if busy() { "等待官方授权…" } else { "开始官方授权" } }
                if busy() { button { class:"btn",onclick:move|_| {if let Some(cancel)=active.peek().as_ref(){cancel.cancel();}},"取消授权" } }
                if configured.as_ref().is_ok_and(|value|value.authorized) { span { class:"tag tag-success","Open 授权已设置" } }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support;

    #[allow(non_snake_case)]
    fn ActionRoot() -> Element {
        let ui = test_support::provide_ui();
        let key = s(&ui.backend().store.settings().unwrap(), "fixtureConfigKey");
        rsx! { SourceAccountAction {site_key:key,action:"addUc"} }
    }

    #[tokio::test]
    async fn config_authorization_requires_a_click_and_opens_the_matching_rust_account_panel() {
        use dioxus::{
            core::Mutation,
            html::{PlatformEventData, SerializedMouseData},
        };
        use std::{any::Any, time::Duration};
        let (_folder, mut dom, ui, mutations) = test_support::build_with_services(
            ActionRoot,
            |store| {
                let sources =
                    crate::sources::Sources::new(Arc::new(Store::open(&store.root).unwrap()))
                        .unwrap();
                let site = sources
                    .add_local(&json!({"name":"Config fixture","api":"csp_Config"}))
                    .unwrap();
                store
                    .save_settings(&json!({"fixtureConfigKey":site["key"]}))
                    .unwrap();
                Accounts::new(Arc::new(Store::open(&store.root).unwrap()))
                    .set_primary(Provider::Quark, "private-cookie")
                    .unwrap();
            },
            |_| {},
        );
        let before = ui
            .backend()
            .store
            .read("cloud-accounts", Value::Null)
            .unwrap();
        assert_eq!(*ui.account_provider.peek(), 0);
        assert_eq!(*ui.page.peek(), Page::Home);
        let rendered = test_support::rendered(&dom);
        assert!(rendered.text.contains("执行操作"));
        assert!(!format!("{}{}", rendered.text, rendered.attributes).contains("private"));
        let id = mutations
            .edits
            .iter()
            .find_map(|edit| match edit {
                Mutation::NewEventListener { name, id } if name == "click" => Some(*id),
                _ => None,
            })
            .unwrap();
        dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
        let event = Event::new(
            Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>,
            true,
        );
        dom.runtime().handle_event("click", event, id);
        let waited = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                dom.render_immediate_to_vec();
                if *ui.page.peek() == Page::Settings {
                    break;
                }
                dom.wait_for_work().await;
            }
        })
        .await;
        assert!(
            waited.is_ok(),
            "page={:?}; toasts={:?}; edits={:?}",
            ui.page.peek(),
            ui.toasts.peek(),
            mutations
        );
        assert_eq!(Provider::ALL[*ui.account_provider.peek()].key(), "uc");
        assert_eq!(
            ui.backend()
                .store
                .read("cloud-accounts", Value::Null)
                .unwrap(),
            before
        );
    }

    #[test]
    fn malformed_authorization_intents_do_not_select_another_service() {
        assert_eq!(authorization_index(&json!({})).unwrap(), 0);
        for provider in [json!(null), json!(12), json!("uc;script"), json!("UC")] {
            assert!(authorization_index(&json!({"provider":provider})).is_err());
        }
    }

    #[allow(non_snake_case)]
    fn PushRoot() -> Element {
        test_support::provide_ui();
        rsx! { PushAccountAuthorization { onchanged:move |_|{} } }
    }

    #[tokio::test]
    async fn push_authorization_ui_starts_only_after_click_and_cancel_releases_listener() {
        use dioxus::{
            core::{ElementId, Mutation},
            html::{PlatformEventData, SerializedMouseData},
        };
        use std::{any::Any, time::Duration};
        fn click(dom: &VirtualDom, id: ElementId) {
            dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
            let event = Event::new(
                Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default()))
                    as Rc<dyn Any>,
                true,
            );
            dom.runtime().handle_event("click", event, id);
        }
        let (_folder, mut dom, ui, mutations) =
            test_support::build_with_services(PushRoot, |_| {}, |_| {});
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("开启临时授权"));
        assert!(!html.contains("一次性授权链接"));
        assert!(!ui.backend().store.root.join("cloud-accounts.json").exists());
        let start = mutations
            .edits
            .iter()
            .find_map(|edit| match edit {
                Mutation::NewEventListener { name, id } if name == "click" => Some(*id),
                _ => None,
            })
            .unwrap();
        click(&dom, start);
        let mut cancel = None;
        let url = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let edits = dom.render_immediate_to_vec();
                if cancel.is_none() {
                    cancel = edits.edits.iter().find_map(|edit| match edit {
                        Mutation::NewEventListener { name, id } if name == "click" => Some(*id),
                        _ => None,
                    });
                }
                let html = dioxus_ssr::render(&dom);
                let parsed = scraper::Html::parse_document(&html);
                if let Some(url) = parsed
                    .select(&scraper::Selector::parse("#push-authorization-url").unwrap())
                    .next()
                    .and_then(|node| node.value().attr("value"))
                {
                    let image = parsed
                        .select(&scraper::Selector::parse("img").unwrap())
                        .next()
                        .unwrap();
                    let image = image.value().attr("src").unwrap();
                    let image = image
                        .strip_prefix(concat!("data:", "image/svg+xml;base64,"))
                        .unwrap();
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(image)
                        .unwrap();
                    assert!(std::str::from_utf8(&decoded).unwrap().contains("<svg"));
                    break url.to_owned();
                }
                dom.wait_for_work().await;
            }
        })
        .await;
        assert!(
            url.is_ok(),
            "text={}; toasts={:?}",
            test_support::rendered(&dom).text,
            ui.toasts.peek()
        );
        let url = url::Url::parse(&url.unwrap()).unwrap();
        let address = format!("127.0.0.1:{}", url.port().unwrap());
        assert!(tokio::net::TcpStream::connect(&address).await.is_ok());
        click(&dom, cancel.unwrap());
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                dom.render_immediate_to_vec();
                if ui
                    .toasts
                    .peek()
                    .iter()
                    .any(|toast| s(toast, "text").contains("临时监听已关闭"))
                {
                    break;
                }
                dom.wait_for_work().await;
            }
        })
        .await
        .unwrap();
        assert!(tokio::net::TcpStream::connect(&address).await.is_err());
        assert!(!dioxus_ssr::render(&dom).contains("一次性授权链接"));
        for provider in [Provider::Ali, Provider::Quark, Provider::Uc, Provider::Bili] {
            assert!(
                !Accounts::new(ui.backend().store.clone())
                    .statuses()
                    .unwrap()
                    .into_iter()
                    .find(|status| status.provider == provider)
                    .unwrap()
                    .configured
            );
        }
    }

    #[allow(non_snake_case)]
    fn Root() -> Element {
        test_support::provide_ui();
        rsx! { CloudAccountSettings {} }
    }

    #[tokio::test]
    async fn account_form_saves_only_the_selected_service_and_clears_drafts_after_save_or_switch() {
        use dioxus::{
            core::{ElementId, Mutation},
            html::{PlatformEventData, SerializedFormData, SerializedMouseData},
        };
        use std::any::Any;

        fn listener(mutations: &dioxus::core::Mutations, event: &str) -> ElementId {
            mutations
                .edits
                .iter()
                .find_map(|edit| match edit {
                    Mutation::NewEventListener { name, id } if name == event => Some(*id),
                    _ => None,
                })
                .unwrap()
        }
        fn form_event(dom: &VirtualDom, id: ElementId, name: &str, value: &str) {
            let event = Event::new(
                Rc::new(PlatformEventData::new(Box::new(SerializedFormData::new(
                    value.to_owned(),
                    Vec::new(),
                )))) as Rc<dyn Any>,
                true,
            );
            dom.runtime().handle_event(name, event, id);
        }
        fn click(dom: &VirtualDom, id: ElementId) {
            let event = Event::new(
                Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default()))
                    as Rc<dyn Any>,
                true,
            );
            dom.runtime().handle_event("click", event, id);
        }
        fn assert_empty_secret(dom: &VirtualDom) {
            let html = dioxus_ssr::render(dom);
            let parsed = scraper::Html::parse_document(&html);
            let input = parsed
                .select(&scraper::Selector::parse("#cloud-account-secret").unwrap())
                .next()
                .unwrap();
            assert!(input.value().attr("value").is_none_or(str::is_empty));
            assert_eq!(input.value().attr("type"), Some("password"));
        }

        let (_folder, mut dom, ui, mutations) =
            test_support::build_with_services(Root, |_| {}, |_| {});
        dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
        let service = listener(&mutations, "change");
        let secret = listener(&mutations, "input");
        let save = listener(&mutations, "click");
        assert_empty_secret(&dom);
        form_event(&dom, secret, "input", "fixture-ali-refresh-private");
        dom.render_immediate_to_vec();
        click(&dom, save);
        dom.render_immediate_to_vec();
        let accounts = Accounts::new(ui.backend().store.clone());
        assert_eq!(
            accounts.credentials(Provider::Ali).unwrap()[Provider::Ali.primary_field()],
            "fixture-ali-refresh-private"
        );
        assert!(
            accounts.credentials(Provider::Quark).unwrap()[Provider::Quark.primary_field()]
                .is_null()
        );
        assert!(
            test_support::rendered(&dom)
                .text
                .contains("阿里云盘：已设置")
        );
        assert_empty_secret(&dom);
        assert!(!dioxus_ssr::render(&dom).contains("fixture-ali-refresh-private"));

        form_event(&dom, secret, "input", "discard-this-draft-private");
        dom.render_immediate_to_vec();
        let quark = Provider::ALL
            .iter()
            .position(|provider| *provider == Provider::Quark)
            .unwrap();
        form_event(&dom, service, "change", &quark.to_string());
        dom.render_immediate_to_vec();
        assert_eq!(*ui.account_provider.peek(), quark);
        assert_empty_secret(&dom);
        assert!(!dioxus_ssr::render(&dom).contains("discard-this-draft-private"));
        form_event(&dom, secret, "input", "__pus=fixture-quark-cookie-private");
        dom.render_immediate_to_vec();
        click(&dom, save);
        dom.render_immediate_to_vec();
        assert_eq!(
            accounts.credentials(Provider::Quark).unwrap()[Provider::Quark.primary_field()],
            "__pus=fixture-quark-cookie-private"
        );
        assert_eq!(
            accounts.credentials(Provider::Ali).unwrap()[Provider::Ali.primary_field()],
            "fixture-ali-refresh-private"
        );
        assert!(
            test_support::rendered(&dom)
                .text
                .contains("夸克网盘：已设置")
        );
        assert_empty_secret(&dom);
        assert!(!dioxus_ssr::render(&dom).contains("fixture-quark-cookie-private"));
    }

    #[allow(non_snake_case)]
    fn Pan123Root() -> Element {
        let mut ui = test_support::provide_ui();
        use_hook(move || {
            ui.account_provider.set(
                Provider::ALL
                    .iter()
                    .position(|provider| *provider == Provider::Pan123)
                    .unwrap(),
            );
        });
        rsx! { CloudAccountSettings {} }
    }

    #[test]
    fn pan123_panel_uses_access_token_without_rendering_the_saved_secret() {
        let (_folder, dom, _ui, mutations) = test_support::build_with_services(
            Pan123Root,
            |store| {
                Accounts::new(Arc::new(Store::open(&store.root).unwrap()))
                    .set_primary(Provider::Pan123, "123-private-saved-token")
                    .unwrap();
            },
            |_| {},
        );
        let rendered = test_support::rendered(&dom);
        assert!(rendered.text.contains("Access Token"));
        assert!(rendered.text.contains("公开分享支持匿名浏览"));
        assert!(rendered.text.contains("123 云盘：已设置"));
        let all = format!("{}{}{mutations:?}", rendered.text, rendered.attributes);
        assert!(!all.contains("123-private-saved-token"));
    }

    #[test]
    fn account_settings_show_status_without_rendering_saved_credentials() {
        let (_folder, dom, _ui, mutations) = test_support::build_with_services(
            Root,
            |store| {
                Accounts::new(Arc::new(Store::open(&store.root).unwrap()))
                    .set_primary(Provider::Ali, "refresh-should-never-render-private")
                    .unwrap();
                Accounts::new(Arc::new(Store::open(&store.root).unwrap()))
                    .set_primary(Provider::Bili, "SESSDATA=should-never-render-private")
                    .unwrap();
                Accounts::new(Arc::new(Store::open(&store.root).unwrap()))
                    .set_primary(Provider::Pan123, "123-should-never-render-private")
                    .unwrap();
            },
            |_| {},
        );
        let rendered = test_support::rendered(&dom);
        assert!(rendered.text.contains("账号授权"));
        assert!(rendered.text.contains("已设置"));
        assert!(rendered.text.contains("阿里云盘"));
        assert!(rendered.text.contains("哔哩哔哩"));
        assert!(rendered.text.contains("123 云盘"));
        assert!(rendered.text.contains("阿里官方 Open 授权"));
        assert!(rendered.text.contains("保存应用配置"));
        assert!(rendered.text.contains("开始官方授权"));
        let attributes = format!("{}{mutations:?}", rendered.attributes);
        assert!(attributes.contains("password"));
        assert!(attributes.contains("autocomplete"));
        assert!(!rendered.text.contains("private"));
        assert!(!attributes.contains("private"));
    }
}
