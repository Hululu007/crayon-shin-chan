use super::*;

#[component]
pub(super) fn ParseSettings() -> Element {
    let ui = use_context::<Ui>();
    let mut list = use_signal(move || ui.report(ui.backend().media.parses()).unwrap_or_default());
    use_effect(move || {
        let _ = *ui.revision.read();
        if let Some(value) = ui.report(ui.backend().media.parses()) {
            list.set(value);
        }
    });
    let all = list.read().clone();
    let count = all.len();
    let custom = all.iter().filter(|item| item["origin"] == "custom").count();
    rsx! {
        section { class: "section",
            div { class: "section-head",
                div { class: "section-title", "本地解析迁移" }
                div { class: "section-more", "保留 {count} 条旧记录（配置 {count-custom} · 手动 {custom}）" }
            }
            div { class: "panel panel-body-pad",
                div { class: "fs-12 text-3", style: "line-height:1.8;margin-bottom:12px",
                    "旧解析接口仅作为迁移记录保留，已停用，不调用。源协议由 Rust 本地适配器处理；未适配或失效的线路会如实报错，可尝试其他线路。"
                }
                if count > 0 {
                    div { class: "list",
                        for item in all {
                            {
                                let url = s(&item, "url");
                                let delete = url.clone();
                                let custom = item["origin"] == "custom";
                                rsx! {
                                    div { class: "list-row",
                                        div { class: "list-row-main",
                                            div { class: "list-row-title",
                                                {s(&item, "name")}
                                                span { class: "tag tag-outline", if custom { "手动记录" } else { "配置记录" } }
                                                span { class: "tag tag-warn", "已停用" }
                                            }
                                            div { class: "list-row-sub mono truncate", "{url}" }
                                        }
                                        if custom {
                                            div { class: "list-row-actions",
                                                button { class: "btn btn-sm btn-danger", onclick: move |_| {
                                                    let address = delete.clone();
                                                    spawn(async move {
                                                        if confirm("删除这条手动解析记录？").await
                                                            && let Some(value) = ui.report(ui.backend().media.remove_parse(&address))
                                                        {
                                                            list.set(value);
                                                        }
                                                    });
                                                },
                                                    Icon { name: "trash", size: 13 }
                                                    "删除手动记录"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    div { class: "fs-13 text-3", "没有保留的旧解析接口记录。" }
                }
            }
        }
    }
}

#[cfg(test)]
mod local_parse_migration_tests {
    use super::*;
    use crate::ui::test_support;

    fn harness() -> Element {
        test_support::provide_ui();
        rsx! {ParseSettings {}}
    }

    #[tokio::test]
    async fn settings_preserve_old_records_without_remote_execution_controls() {
        let (_folder, dom, ui) = test_support::build_with_store(harness, |store| {
            store.write("sources", &json!([{
                "id":"migration","name":"迁移订阅","url":"https://source.invalid/config.json","enabled":true,
                "raw":{"sites":[],"parses":[{"name":"订阅旧接口","url":"https://config.invalid/?url="}]}
            }])).unwrap();
            store
                .write(
                    "parses",
                    &json!([{"name":"手动旧接口","url":"https://custom.invalid/?url="}]),
                )
                .unwrap();
        });
        let view = test_support::rendered(&dom);
        for retained in [
            "本地解析迁移",
            "不调用",
            "Rust 本地适配器",
            "订阅旧接口",
            "https://config.invalid/?url=",
            "手动旧接口",
            "https://custom.invalid/?url=",
        ] {
            assert!(view.text.contains(retained), "{retained}: {}", view.text);
        }
        assert_eq!(view.text.matches("删除手动记录").count(), 1);
        for removed in ["测一下", "逐个测一遍", "清空排行", "接口地址", "添加"] {
            assert!(!view.text.contains(removed), "{removed}: {}", view.text);
        }
        assert_eq!(ui.backend().media.parses().unwrap().len(), 2);
        assert_eq!(
            ui.backend()
                .store
                .read("parses", json!([]))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn settings_have_no_remote_parse_or_ranking_write_path() {
        let source = include_str!("parses.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        for removed in ["test_parse", "add_parse", "run_test", "parse-stats"] {
            assert!(
                !source.contains(removed),
                "解析迁移页仍保留执行路径：{removed}"
            );
        }
    }
}
