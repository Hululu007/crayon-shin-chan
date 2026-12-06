use super::*;
use crate::ui::test_support;
use dioxus::core::{AttributeValue, DynamicNode, ElementId, TemplateAttribute, TemplateNode};
use dioxus::html::{PlatformEventData, SerializedFormData};
use std::{any::Any, cell::RefCell};

const FIRST: &str = "https://crayon-inline.invalid/download/fixture/0.mp4";
const SECOND: &str = "https://crayon-inline.invalid/download/fixture/1.mkv";

#[derive(Clone)]
struct Fixture {
    result: Value,
    file_selection: bool,
    calls: Rc<RefCell<Vec<String>>>,
}

fn harness() -> Element {
    let fixture = use_context::<Fixture>();
    let mut chosen = use_signal(String::new);
    let address = playback_address(&fixture.result, &chosen.read());
    let calls = fixture.calls.clone();
    rsx! {
        PlaybackQuality {
            variants: array(&fixture.result["urls"]),
            address: address.clone(),
            file_selection: fixture.file_selection,
            busy: false,
            onchoose: move |address: String| {
                calls.borrow_mut().push(address.clone());
                chosen.set(address);
            }
        }
        output { aria_label: "fixture playback address", "{address}" }
    }
}

fn build(file_selection: bool) -> (VirtualDom, Rc<RefCell<Vec<String>>>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let result = json!({
        "ok": true,
        "url": if file_selection { "" } else { FIRST },
        "selectionRequired": file_selection,
        "selectionKind": if file_selection { "file" } else { "quality" },
        "urls": [
            {"name": if file_selection { "第一部.mp4" } else { "高清" }, "url": FIRST},
            {"name": if file_selection { "第二部.mkv" } else { "流畅" }, "url": SECOND}
        ]
    });
    let mut dom = VirtualDom::new(harness);
    dom.provide_root_context(Fixture {
        result,
        file_selection,
        calls: calls.clone(),
    });
    dom.rebuild_to_vec();
    (dom, calls)
}

struct SelectState {
    id: ElementId,
    value: String,
    label: String,
}

fn select_state(dom: &VirtualDom) -> SelectState {
    fn template_select(
        template: &TemplateNode,
        node: &VNode,
        dom: &VirtualDom,
    ) -> Option<SelectState> {
        let TemplateNode::Element {
            tag,
            attrs,
            children,
            ..
        } = template
        else {
            return None;
        };
        if *tag == "select"
            && attrs.iter().any(|attr| {
                matches!(
                    attr,
                    TemplateAttribute::Static {
                        name: "id",
                        value: "source-quality",
                        ..
                    }
                )
            })
        {
            let text = |wanted| {
                attrs
                    .iter()
                    .find_map(|attr| match attr {
                        TemplateAttribute::Static { name, value, .. } if *name == wanted => {
                            Some((*value).to_owned())
                        }
                        TemplateAttribute::Dynamic { id } => node.dynamic_attrs[*id]
                            .iter()
                            .find_map(|attr| match &attr.value {
                                AttributeValue::Text(value) if attr.name == wanted => {
                                    Some(value.clone())
                                }
                                _ => None,
                            }),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("挂载选择框缺少 {wanted}"))
            };
            let id = attrs
                .iter()
                .find_map(|attr| match attr {
                    TemplateAttribute::Dynamic { id } => node.mounted_dynamic_attribute(*id, dom),
                    _ => None,
                })
                .expect("选择框没有挂载事件目标");
            return Some(SelectState {
                id,
                value: text("value"),
                label: text("aria-label"),
            });
        }
        children
            .iter()
            .find_map(|child| template_select(child, node, dom))
    }
    fn visit(node: &VNode, dom: &VirtualDom, found: &mut Vec<SelectState>) {
        for root in node.template.roots {
            if let Some(state) = template_select(root, node, dom) {
                found.push(state);
            }
        }
        for (index, child) in node.dynamic_nodes.iter().enumerate() {
            match child {
                DynamicNode::Fragment(nodes) => {
                    for child in nodes {
                        visit(child, dom, found);
                    }
                }
                DynamicNode::Component(component) => {
                    if let Some(scope) = component.mounted_scope(index, node, dom) {
                        visit(scope.root_node(), dom, found);
                    }
                }
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    visit(dom.base_scope().root_node(), dom, &mut found);
    assert_eq!(found.len(), 1, "应仅挂载一个播放选择框");
    found.pop().unwrap()
}

fn change(dom: &mut VirtualDom, value: &str) {
    let target = select_state(dom).id;
    dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
    let event = Event::new(
        Rc::new(PlatformEventData::new(Box::new(SerializedFormData::new(
            value.to_owned(),
            vec![],
        )))) as Rc<dyn Any>,
        true,
    );
    dom.runtime().handle_event("change", event, target);
    dom.render_immediate_to_vec();
}

#[test]
fn multiple_files_render_without_an_automatic_first_selection() {
    let (dom, calls) = build(true);
    let state = select_state(&dom);
    assert_eq!(state.label, "播放文件");
    assert_eq!(state.value, "");
    assert!(calls.borrow().is_empty());
    let view = test_support::rendered(&dom);
    for text in ["请选择播放文件", "第一部.mp4", "第二部.mkv"] {
        assert!(
            view.text.contains(text),
            "缺少文件选择内容 {text}；{}",
            view.text
        );
    }
    assert!(!view.text.contains(FIRST));
    assert!(!view.text.contains(SECOND));
}

#[test]
fn choosing_index_zero_dispatches_and_updates_the_playback_address() {
    let (mut dom, calls) = build(true);
    change(&mut dom, "0");
    assert_eq!(&*calls.borrow(), &[FIRST.to_owned()]);
    assert_eq!(select_state(&dom).value, "0");
    let view = test_support::rendered(&dom);
    assert!(view.text.contains(FIRST));
    assert!(!view.text.contains(SECOND));
    assert!(!view.text.contains("请选择播放文件"));
    change(&mut dom, "0");
    assert_eq!(calls.borrow().len(), 1, "重复选择不应再次切换");
    change(&mut dom, "1");
    assert_eq!(&*calls.borrow(), &[FIRST.to_owned(), SECOND.to_owned()]);
    assert_eq!(select_state(&dom).value, "1");
    assert!(test_support::rendered(&dom).text.contains(SECOND));
}

#[test]
fn malformed_and_out_of_bounds_changes_do_not_choose_a_file() {
    let (mut dom, calls) = build(true);
    for value in [
        "",
        "not-a-number",
        "-1",
        "2",
        "999999999999999999999999999999",
    ] {
        change(&mut dom, value);
        assert!(calls.borrow().is_empty(), "非法选择触发了回调：{value}");
        assert_eq!(select_state(&dom).value, "");
        assert!(!test_support::rendered(&dom).text.contains(FIRST));
    }
    change(&mut dom, "0");
    change(&mut dom, "2");
    change(&mut dom, "invalid");
    assert_eq!(&*calls.borrow(), &[FIRST.to_owned()]);
    assert_eq!(select_state(&dom).value, "0");
    assert!(test_support::rendered(&dom).text.contains(FIRST));
}

#[test]
fn ordinary_quality_menu_keeps_its_default_and_changes_to_another_variant() {
    let (mut dom, calls) = build(false);
    let state = select_state(&dom);
    assert_eq!(state.label, "播放清晰度");
    assert_eq!(state.value, "0");
    let view = test_support::rendered(&dom);
    assert!(view.text.contains("高清"));
    assert!(view.text.contains("流畅"));
    assert!(view.text.contains(FIRST));
    assert!(!view.text.contains("请选择播放文件"));
    assert!(calls.borrow().is_empty());
    change(&mut dom, "0");
    assert!(calls.borrow().is_empty());
    change(&mut dom, "1");
    assert_eq!(&*calls.borrow(), &[SECOND.to_owned()]);
    assert_eq!(select_state(&dom).value, "1");
    let view = test_support::rendered(&dom);
    assert!(view.text.contains(SECOND));
    assert!(!view.text.contains(FIRST));
}
