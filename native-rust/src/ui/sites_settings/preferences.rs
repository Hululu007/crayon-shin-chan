use super::*;

fn ed2k_servers_text(value: &Value) -> String {
    match value.as_array() {
        Some(entries) => entries
            .iter()
            .map(|entry| {
                entry
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| entry.to_string())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        None => value.to_string(),
    }
}

fn parse_ed2k_servers_text(text: &str) -> Result<Value> {
    if text.len() > 256 {
        anyhow::bail!("eD2k 服务节点最多 4 个，每行一个 IPv4:端口");
    }
    let value = json!(text.lines().collect::<Vec<_>>());
    crate::storage::ed2k_servers(&value)?;
    Ok(value)
}

fn ed2k_servers_patch(original: &Value, text: &str) -> Result<Value> {
    if ed2k_servers_text(original) == text {
        crate::storage::ed2k_servers(original)?;
    }
    parse_ed2k_servers_text(text)
}

#[component]
pub(super) fn GeneralSettings() -> Element {
    let ui = use_context::<Ui>();
    let mut draft = use_signal(|| ui.settings.peek().clone());
    let mut ed2k_draft = use_signal(|| ed2k_servers_text(&ui.settings.peek()["ed2kServers"]));
    let mut save_error = use_signal(String::new);
    use_effect(move || {
        let settings = ui.settings.read().clone();
        ed2k_draft.set(ed2k_servers_text(&settings["ed2kServers"]));
        draft.set(settings);
        save_error.set(String::new());
    });
    let ed2k_text = ed2k_draft.read().clone();
    let data = draft.read().clone();
    let ed2k_error = ed2k_servers_patch(&data["ed2kServers"], &ed2k_text)
        .err()
        .map(|error| format!("eD2k 节点配置无效：{error:#}"))
        .unwrap_or_default();
    let valid_ed2k = ed2k_error.is_empty();
    let dirty = *draft.read() != *ui.settings.read()
        || ed2k_text != ed2k_servers_text(&ui.settings.read()["ed2kServers"]);
    rsx! {section{class:"section",div{class:"section-head",div{class:"section-title","通用"}div{class:"section-more",if !valid_ed2k{"设置无效"}else if dirty{"有未保存的修改"}else{"已保存"}}}div{class:"panel",
        div{class:"form-row",
            for (field,label,min,max,fallback,hint) in [("concurrency","聚合搜索并发数",1,32,8,"同时请求的站点数量，过大可能被部分站点限流（1–32）"),("timeout","请求超时（秒）",3,120,20,"单个站点搜索与详情请求的最长等待时间")]{div{class:"field",label{"{label}"}input{class:"input",r#type:"number",min:"{min}",max:"{max}",value:s(&data,field),oninput:move |e|draft.write()[field]=json!(e.value().parse::<usize>().unwrap_or(fallback).clamp(min,max))}div{class:"field-hint","{hint}"}}}
            div{class:"field",label{"界面密度"}select{class:"input",value:s(&data,"density"),onchange:move |e|draft.write()["density"]=json!(e.value()),option{value:"compact","紧凑（推荐，信息更多）"}option{value:"comfortable","宽松"}}}
            div{class:"field",style:"flex:0 0 140px",label{"强调色"}div{class:"hstack",input{class:"input",r#type:"color",style:"width:48px;padding:2px",value:s(&data,"accent"),oninput:move |e|draft.write()["accent"]=json!(e.value())}span{class:"mono fs-12",{s(&data,"accent")}}}}
            div{class:"field",label{"搜索结果过滤解说"}div{class:"hstack",Toggle{checked:flag(&data["filterCommentary"],true),title:"过滤解说 / 速看 / 混剪",onchange:move |value|draft.write()["filterCommentary"]=json!(value)}span{class:"fs-13 text-2",if flag(&data["filterCommentary"],true){"隐藏解说 / 速看 / 混剪"}else{"全部显示"}}}div{class:"field-hint","采集站常把解说和正片放一起，默认挡掉"}}
        }
        div{class:"field",style:"margin-top:8px",label{"User-Agent"}input{class:"input",value:s(&data,"userAgent"),oninput:move |e|draft.write()["userAgent"]=json!(e.value())}div{class:"field-hint","部分站点会校验 UA，异常时可以先恢复默认"}}
        div{class:"divider"}
        div{class:"field",label{r#for:"ed2k-servers","eD2k 服务节点"}textarea{id:"ed2k-servers",class:"input mono",aria_label:"eD2k 服务节点",rows:"4",spellcheck:"false",placeholder:"IPv4:端口，每行一个，最多 4 个",value:ed2k_text,oninput:move |event|{ed2k_draft.set(event.value());save_error.set(String::new());}}div{class:"field-hint","每行一个 IPv4:端口，最多 4 个，不含空格。留空表示未配置服务发现节点；不会自动添加公共节点。"}if !valid_ed2k{div{class:"banner banner-danger",role:"alert","{ed2k_error}"}}}
        div{class:"divider"}
        div{class:"field",label{"弹幕服务"}div{class:"hstack",Toggle{checked:flag(&data["danmaku"]["enabled"],true),title:"启用在线弹幕搜索",onchange:move |value|draft.write()["danmaku"]["enabled"]=json!(value)}span{class:"fs-13 text-2",if flag(&data["danmaku"]["enabled"],true){"允许播放页在线搜索弹幕"}else{"已关闭在线弹幕"}}}div{class:"field-hint","在线搜索走兼容弹弹 play 的服务；本地 XML 导入不受此开关影响。"}}
        div{class:"field",label{"弹幕服务地址"}input{class:"input mono",placeholder:"例如 https://你的-danmu_api.example.com/87654321",value:s(&data["danmaku"],"baseUrl"),oninput:move |e|draft.write()["danmaku"]["baseUrl"]=json!(e.value())}div{class:"field-hint","服务端需提供 /api/v2/search/anime、/api/v2/bangumi/:id 和 /api/v2/comment/:id 接口；不要把密钥写进播放地址。"}}
        div{class:"divider"}
        div{class:"field",label{"实时超分"}select{class:"input",value:s(&data,"superResolution"),onchange:move |e|draft.write()["superResolution"]=json!(e.value()),
            option{value:"auto","自动（推荐）"}option{value:"off","关闭，保持原画"}option{value:"low","轻量放大"}option{value:"balanced","FSR 均衡"}option{value:"high","FSR 高画质"}
        }div{class:"field-hint","根据视频和窗口大小、播放流畅度自动调整；性能充足时提高画质，负载过高时恢复原画。手选档位为画质上限。保存后在下次播放生效；播放中可在播放页实时调整，成功后自动保存。"}}
        if !save_error.read().is_empty(){div{class:"banner banner-danger",role:"alert","{save_error}"}}
        div{class:"hstack",style:"margin-top:14px",button{class:"btn btn-primary",aria_label:"保存通用设置",disabled:!dirty || !valid_ed2k,onclick:move |_|{
            let servers = match ed2k_servers_patch(&draft.peek()["ed2kServers"], &ed2k_draft.peek()) {
                Ok(servers) => servers,
                Err(error) => { save_error.set(format!("eD2k 节点配置无效：{error:#}")); return; }
            };
            let mut patch = draft.peek().clone();
            patch["ed2kServers"] = servers;
            match ui.backend().store.save_settings(&patch) {
                Ok(settings) => { replace(ui.settings, settings); save_error.set(String::new()); ui.notify("设置已保存","success"); }
                Err(error) => save_error.set(format!("设置保存失败：{error:#}")),
            }
        },"保存设置"}button{class:"btn",disabled:!dirty,onclick:move |_|{let settings=ui.settings.peek().clone();ed2k_draft.set(ed2k_servers_text(&settings["ed2kServers"]));draft.set(settings);save_error.set(String::new());},"放弃修改"}}
    }}}
}

#[component]
pub(super) fn AiSettings() -> Element {
    let ui = use_context::<Ui>();
    let mut draft = use_signal(|| ui.settings.peek()["ai"].clone());
    let mut show = use_signal(|| false);
    use_effect(move || draft.set(ui.settings.read()["ai"].clone()));
    let data = draft.read().clone();
    let dirty = data != ui.settings.read()["ai"];
    rsx! {section{class:"section",div{class:"section-head",div{class:"section-title","AI 总结"}div{class:"section-more",if dirty{"有未保存的修改"}else if s(&data,"apiKey").is_empty(){"还没配置 API Key"}else{"已配置"}}}div{class:"panel panel-body-pad",
        div{class:"field",label{"DeepSeek API Key"}div{class:"hstack",input{class:"input mono grow",r#type:if *show.read(){"text"}else{"password"},placeholder:"sk-...",autocomplete:"off",spellcheck:"false",value:s(&data,"apiKey"),oninput:move |e|draft.write()["apiKey"]=json!(e.value())}button{class:"btn btn-sm",onclick:move |_|show.toggle(),if *show.read(){"隐藏"}else{"显示"}}}div{class:"field-hint","在 platform.deepseek.com 的「API keys」里创建。只保存在本机 data/settings.json。"}}
        div{class:"field",style:"max-width:260px",label{"模型"}input{class:"input mono",list:"ai-models",value:s(&data,"model"),oninput:move |e|draft.write()["model"]=json!(e.value())}datalist{id:"ai-models",option{value:"deepseek-flash"}option{value:"deepseek-v4-pro"}}div{class:"field-hint","使用支持所选总结方式的模型；画面总结需要视觉能力。"}}
        div{class:"field",label{"接口地址"}input{class:"input mono",placeholder:"留空 = https://api.deepseek.com",value:s(&data,"baseUrl"),oninput:move |e|draft.write()["baseUrl"]=json!(e.value())}div{class:"field-hint","换成任何兼容的服务都可以，会自动拼 /chat/completions"}}
        div{class:"banner banner-info","点播放页的「AI 总结本集」时，会把片名、集名、类型、年份、演员和站点简介发给配置的 AI 服务；画面总结还会发送抽取的画面。不会发送播放地址，也不会在后台自动调用。"}
        div{class:"hstack",style:"margin-top:14px",button{class:"btn btn-primary",disabled:!dirty,onclick:move |_|ui.patch(json!({"ai":draft.peek().clone()})),"保存设置"}button{class:"btn",disabled:!dirty,onclick:move |_|draft.set(ui.settings.peek()["ai"].clone()),"放弃修改"}}
    }}}
}

#[cfg(test)]
mod builtin_playback_tests {
    use super::*;
    use crate::ui::test_support;

    fn harness() -> Element {
        test_support::provide_ui();
        rsx! {GeneralSettings {}}
    }

    #[tokio::test]
    async fn settings_keep_builtin_controls_without_external_player_configuration_or_detection() {
        let (_folder, dom, _) = test_support::build(harness);
        let view = test_support::rendered(&dom);
        assert!(view.text.contains("实时超分"));
        assert!(view.text.contains("弹幕服务"));
        for removed in [
            "外部播放器",
            "检测本机播放器",
            "参数模板",
            "PotPlayer",
            "mpv",
            "VLC",
        ] {
            assert!(!view.text.contains(removed), "仍有外部入口：{removed}");
        }
    }
}

#[cfg(test)]
mod ed2k_settings_tests {
    use super::*;
    use crate::ui::test_support;
    use dioxus::{
        core::{DynamicNode, ElementId, TemplateAttribute, TemplateNode},
        html::{PlatformEventData, SerializedFormData, SerializedMouseData},
    };
    use std::any::Any;

    fn harness() -> Element {
        test_support::provide_ui();
        rsx! { GeneralSettings {} }
    }

    fn target(dom: &VirtualDom, tag: &str, label: &str) -> ElementId {
        fn template_target(
            template: &TemplateNode,
            node: &VNode,
            dom: &VirtualDom,
            tag: &str,
            label: &str,
        ) -> Option<ElementId> {
            let TemplateNode::Element {
                tag: actual,
                attrs,
                children,
                ..
            } = template
            else {
                return None;
            };
            if *actual == tag && attrs.iter().any(|attr| matches!(attr, TemplateAttribute::Static { name: "aria-label", value, .. } if *value == label)) {
                return attrs.iter().find_map(|attr| match attr {
                    TemplateAttribute::Dynamic { id } => node.mounted_dynamic_attribute(*id, dom),
                    _ => None,
                });
            }
            children
                .iter()
                .find_map(|child| template_target(child, node, dom, tag, label))
        }
        fn visit(
            node: &VNode,
            dom: &VirtualDom,
            tag: &str,
            label: &str,
            found: &mut Vec<ElementId>,
        ) {
            for root in node.template.roots {
                if let Some(id) = template_target(root, node, dom, tag, label) {
                    found.push(id);
                }
            }
            for (index, child) in node.dynamic_nodes.iter().enumerate() {
                match child {
                    DynamicNode::Fragment(nodes) => {
                        for child in nodes {
                            visit(child, dom, tag, label, found);
                        }
                    }
                    DynamicNode::Component(component) => {
                        if let Some(scope) = component.mounted_scope(index, node, dom) {
                            visit(scope.root_node(), dom, tag, label, found);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut found = Vec::new();
        visit(dom.base_scope().root_node(), dom, tag, label, &mut found);
        assert_eq!(found.len(), 1, "应有唯一的 {tag} 事件目标：{label}");
        found[0]
    }

    fn settle(dom: &mut VirtualDom) {
        dom.render_immediate_to_vec();
        dom.render_immediate_to_vec();
    }

    fn input(dom: &mut VirtualDom, value: &str) {
        let id = target(dom, "textarea", "eD2k 服务节点");
        dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
        let event = Event::new(
            Rc::new(PlatformEventData::new(Box::new(SerializedFormData::new(
                value.to_owned(),
                vec![],
            )))) as Rc<dyn Any>,
            true,
        );
        dom.runtime().handle_event("input", event, id);
        settle(dom);
    }

    fn save(dom: &mut VirtualDom) {
        let id = target(dom, "button", "保存通用设置");
        dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
        let event = Event::new(
            Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>,
            true,
        );
        dom.runtime().handle_event("click", event, id);
        settle(dom);
    }

    fn form_state(dom: &VirtualDom) -> (String, bool) {
        let html = dioxus_ssr::render(dom);
        let parsed = scraper::Html::parse_document(&html);
        let textarea = parsed
            .select(&scraper::Selector::parse("textarea#ed2k-servers").unwrap())
            .next()
            .expect("缺少原生节点输入框");
        let value = textarea
            .value()
            .attr("value")
            .map(str::to_owned)
            .unwrap_or_else(|| textarea.text().collect());
        let save = parsed
            .select(&scraper::Selector::parse("button[aria-label='保存通用设置']").unwrap())
            .next()
            .unwrap();
        (value, save.value().attr("disabled").is_some())
    }

    fn assert_no_success(ui: Ui) {
        assert!(
            !ui.toasts
                .peek()
                .iter()
                .any(|toast| toast["kind"] == "success"),
            "失败时不应提示成功：{:?}",
            ui.toasts.peek()
        );
    }

    #[test]
    fn multiline_draft_parser_accepts_empty_or_crlf_and_rejects_invalid_nodes() {
        assert_eq!(parse_ed2k_servers_text("").unwrap(), json!([]));
        assert_eq!(
            parse_ed2k_servers_text("127.0.0.1:4661\r\n10.0.0.1:4242\n").unwrap(),
            json!(["127.0.0.1:4661", "10.0.0.1:4242"])
        );
        for text in [
            " ",
            "\n",
            "127.0.0.1:4661\n\n10.0.0.1:4242",
            "localhost:4661",
            "[::1]:4661",
            "0.0.0.0:4661",
            "224.0.0.1:4661",
            "255.255.255.255:4661",
            "127.0.0.1:0",
            "127.0.0.1:4661 ",
            "127.0.0.1:4661\n127.0.0.1:4661",
            "127.0.0.1:1\n127.0.0.1:2\n127.0.0.1:3\n127.0.0.1:4\n127.0.0.1:5",
        ] {
            assert!(
                parse_ed2k_servers_text(text).is_err(),
                "接受了非法草稿：{text:?}"
            );
        }
        assert!(parse_ed2k_servers_text(&"1".repeat(257)).is_err());
    }

    #[test]
    fn unchanged_invalid_stored_values_require_explicit_repair() {
        for original in [
            json!(null),
            json!([42]),
            json!([""]),
            json!(["127.0.0.1:4661\n"]),
        ] {
            assert!(
                ed2k_servers_patch(&original, &ed2k_servers_text(&original)).is_err(),
                "静默修复了已存非法值：{original}"
            );
        }
        assert_eq!(
            ed2k_servers_patch(&json!(["127.0.0.1:4661\n"]), "127.0.0.1:4661").unwrap(),
            json!(["127.0.0.1:4661"])
        );
    }

    #[tokio::test]
    async fn renders_native_multiline_setting_and_saves_only_after_an_explicit_click() {
        let (folder, mut dom, ui) = test_support::build(harness);
        settle(&mut dom);
        assert_eq!(form_state(&dom), (String::new(), true));
        assert!(
            test_support::rendered(&dom)
                .text
                .contains("不会自动添加公共节点")
        );
        input(&mut dom, "127.0.0.1:4661\n10.0.0.1:4242");
        assert_eq!(
            form_state(&dom),
            ("127.0.0.1:4661\n10.0.0.1:4242".into(), false)
        );
        assert_eq!(
            ui.backend().store.settings().unwrap()["ed2kServers"],
            json!([])
        );
        assert_no_success(ui);
        save(&mut dom);
        let expected = json!(["127.0.0.1:4661", "10.0.0.1:4242"]);
        assert_eq!(ui.settings.peek()["ed2kServers"], expected);
        assert_eq!(
            Store::open(folder.path()).unwrap().settings().unwrap()["ed2kServers"],
            expected
        );
        assert!(form_state(&dom).1);
        assert!(
            ui.toasts
                .peek()
                .iter()
                .any(|toast| toast["kind"] == "success" && toast["text"] == "设置已保存")
        );
    }

    #[tokio::test]
    async fn invalid_input_disables_save_and_synthetic_click_cannot_bypass_validation() {
        let (folder, mut dom, ui) = test_support::build_with_store(harness, |store| {
            store
                .save_settings(&json!({"ed2kServers": ["127.0.0.1:4661"], "accent": "#123456"}))
                .unwrap();
        });
        settle(&mut dom);
        let before = ui.settings.peek().clone();
        let path = folder.path().join("settings.json");
        let bytes = std::fs::read(&path).unwrap();
        input(&mut dom, "localhost:4661");
        assert!(form_state(&dom).1);
        let view = test_support::rendered(&dom);
        assert!(view.text.contains("eD2k 节点配置无效"));
        assert!(view.attributes.contains("alert"));
        save(&mut dom);
        assert_eq!(*ui.settings.peek(), before);
        assert_eq!(ui.backend().store.settings().unwrap(), before);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_no_success(ui);
    }

    #[tokio::test]
    async fn invalid_stored_nodes_stay_visible_and_can_be_explicitly_repaired() {
        let invalid = json!(["127.0.0.1:4661\n"]);
        let (folder, mut dom, ui) = test_support::build_with_store(harness, |store| {
            store
                .write("settings", &json!({"ed2kServers": invalid}))
                .unwrap();
        });
        settle(&mut dom);
        assert!(
            test_support::rendered(&dom)
                .text
                .contains("eD2k 节点配置无效")
        );
        assert_eq!(form_state(&dom), ("127.0.0.1:4661\n".into(), true));
        save(&mut dom);
        assert_eq!(
            ui.backend().store.settings().unwrap()["ed2kServers"],
            invalid
        );
        assert_no_success(ui);
        input(&mut dom, "127.0.0.1:4661");
        assert!(!form_state(&dom).1);
        save(&mut dom);
        assert_eq!(
            Store::open(folder.path()).unwrap().settings().unwrap()["ed2kServers"],
            json!(["127.0.0.1:4661"])
        );
    }

    #[tokio::test]
    async fn failed_disk_write_keeps_confirmed_settings_and_never_reports_success() {
        let (folder, mut dom, ui) = test_support::build_with_store(harness, |store| {
            store
                .save_settings(&json!({"ed2kServers": ["127.0.0.1:4661"]}))
                .unwrap();
        });
        settle(&mut dom);
        let before = ui.settings.peek().clone();
        let path = folder.path().join("settings.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        input(&mut dom, "127.0.0.1:4242");
        save(&mut dom);
        assert!(test_support::rendered(&dom).text.contains("设置保存失败"));
        assert_eq!(*ui.settings.peek(), before);
        assert_eq!(ui.backend().store.settings().unwrap(), before);
        assert_eq!(form_state(&dom), ("127.0.0.1:4242".into(), false));
        assert_no_success(ui);
        assert!(path.is_dir());
        assert!(
            !std::fs::read_dir(folder.path()).unwrap().any(|entry| entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|extension| extension == "tmp")),
            "存储失败遗留临时文件"
        );
    }
}
