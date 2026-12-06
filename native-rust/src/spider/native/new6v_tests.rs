use super::*;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, Response, Uri},
    routing::any,
};
use std::{collections::BTreeMap, sync::Mutex as StdMutex};
const MAGNET: &str =
    "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=%E7%A3%81%E5%8A%9B+%E7%89%87";
const ED2K: &str =
    "ed2k://|file|%E7%AC%AC%E4%B8%80%E9%9B%86.mkv|123|0123456789abcdef0123456789abcdef|/";

type ObservedRequest = (Method, String, BTreeMap<String, String>);

#[derive(Default)]
struct StateData {
    fault: StdMutex<String>,
    seen: StdMutex<Vec<ObservedRequest>>,
    failures: StdMutex<Vec<String>>,
}
struct Fixture {
    site: Value,
    source: New6v,
    state: Arc<StateData>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let site = json!({"spiderClass":"com.github.catvod.spider.New6v","ext":base,"header":{"Cookie":"private","Authorization":"private","X-Private":"private"}});
        let state = Arc::new(StateData::default());
        let router = Router::new()
            .fallback(any(handle))
            .with_state(state.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            source: New6v::new(&site).unwrap(),
            site,
            state,
            server,
        }
    }
    fn request<'a>(&self, cancel: &'a CancellationToken) -> Request<'a> {
        Request::new(&self.site, 2.0, cancel).unwrap()
    }
    fn fault(&self, fault: &str) {
        *self.state.fault.lock().unwrap() = fault.into();
    }
    fn count(&self) -> usize {
        self.state.seen.lock().unwrap().len()
    }
    fn clean(&self) {
        let failures = self.state.failures.lock().unwrap();
        assert!(failures.is_empty(), "{failures:?}");
    }
}
fn card() -> String {
    "<li><a href='/film/1.html'><h2>前缀《分类电影》后缀</h2><img src='https://image.invalid/poster.jpg'></a><span class='info_date'>昨天</span></li>".into()
}
async fn handle(
    State(state): State<Arc<StateData>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let form = url::form_urlencoded::parse(&body)
        .into_owned()
        .collect::<BTreeMap<_, _>>();
    state
        .seen
        .lock()
        .unwrap()
        .push((method.clone(), uri.path().into(), form));
    {
        let mut failures = state.failures.lock().unwrap();
        if headers.get("user-agent").and_then(|v| v.to_str().ok()) != Some(UA) {
            failures.push("wrong UA".into());
        }
        for name in ["cookie", "authorization", "x-private"] {
            if headers.contains_key(name) {
                failures.push(format!("leaked {name}"));
            }
        }
        let expected = format!("http://{}/", headers["host"].to_str().unwrap());
        if headers.get("referer").and_then(|v| v.to_str().ok()) != Some(expected.as_str()) {
            failures.push("wrong Referer".into());
        }
        let search = uri.path() == "/e/search/index.php";
        if (search && method != Method::POST) || (!search && method != Method::GET) {
            failures.push("wrong method".into());
        }
        if search
            && headers
                .get("content-type")
                .is_none_or(|v| v != "application/x-www-form-urlencoded")
        {
            failures.push("wrong form content type".into());
        }
    }
    let fault = state.fault.lock().unwrap().clone();
    if fault == "delay" {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    if fault == "redirect" {
        return Response::builder()
            .status(302)
            .header("location", "http://localhost:9/no-offload")
            .body(Body::empty())
            .unwrap();
    }
    let page = if fault == "oversize" {
        "x".repeat(MAX_RESPONSE + 1)
    } else if fault == "challenge" {
        "<title>Access denied</title>".into()
    } else if fault == "missing" {
        "<html>unrecognized</html>".into()
    } else if uri.path() == "/" {
        let href = if fault == "cross-card" {
            "https://evil.invalid/film/"
        } else {
            "/film/"
        };
        format!(
            "<ul id='menus'><li><a href='/'>首页</a></li><li><a href='/new/'>最新电影</a></li><li><a href='/old/'>旧版</a></li><li><a href='{href}'>电影</a></li><li><a href='/qian/'>抢先</a></li><li><a href='/single.html'>专题</a></li></ul>"
        )
    } else if uri.path() == "/film/1.html" {
        let href = if fault == "bad-percent" {
            "magnet:?xt=urn:btih:test&dn=%ZZ"
        } else {
            MAGNET
        };
        let links = if fault == "too-many-episodes" {
            format!("<a href='{ED2K}'>集</a>").repeat(MAX_ITEMS + 1)
        } else if fault == "no-links" {
            String::new()
        } else {
            format!("<a href='{ED2K}'>fallback</a><a href='{href}'>fallback2</a>")
        };
        format!(
            "<div id='content'><div><h1>详情标题</h1></div></div><div id='post_content'><img src='https://image.invalid/detail.jpg'>{links}<a href='https://evil.invalid/player'>无关外链</a></div>"
        )
    } else if uri.path().starts_with("/qian/") {
        "<div id='tab-content'><li><a href='/film/1.html'>前缀《抢先片》尾巴</a></li></div>".into()
    } else {
        let cards = if fault == "too-many" {
            card().repeat(MAX_ITEMS + 1)
        } else if fault == "cross-card" {
            card().replace("/film/1.html", "https://evil.invalid/film.html")
        } else {
            card()
        };
        format!("<ul id='post_container'>{cards}</ul>")
    };
    Response::builder()
        .status(200)
        .header("content-type", "text/html; charset=utf-8")
        .header("set-cookie", "never-reused=1; Path=/")
        .body(Body::from(if fault == "bad-utf8" {
            vec![0xff]
        } else {
            page.into_bytes()
        }))
        .unwrap()
}
#[test]
fn no_default_host_and_invalid_root_and_download_inputs_remain_explicit() {
    assert!(New6v::new(&json!({})).is_err());
    for raw in [
        "",
        "https://user:pass@host/",
        "https://host/?q=x",
        "file:///x",
        " https://host/",
    ] {
        assert!(New6v::new(&json!({"ext":raw})).is_err(), "{raw}");
    }
    assert_eq!(decode_form("中文+%E7%89%87").unwrap(), "中文 片");
    assert!(decode_form("%ZZ").is_err());
    assert!(decode_form("%FF").is_err());
}
#[tokio::test]
async fn home_menu_category_pagination_templates_and_exact_search_post() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut req = f.request(&cancel);
    let home = f
        .source
        .call("home", &json!({"filter":true}), &mut req)
        .await
        .unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"/film/","type_name":"电影"},{"type_id":"/qian/","type_name":"抢先"},{"type_id":"/single.html","type_name":"专题"}])
    );
    assert_eq!(home["filters"], json!({}));
    let normal = f
        .source
        .call("category", &json!({"tid":"/film/","pg":"2"}), &mut req)
        .await
        .unwrap();
    assert_eq!(normal["page"], "2");
    assert_eq!(normal["pagecount"], i32::MAX);
    assert_eq!(normal["limit"], 1);
    assert_eq!(normal["total"], i32::MAX);
    assert_eq!(normal["list"][0]["vod_name"], "前缀《分类电影》后缀");
    assert_eq!(
        normal["list"][0]["vod_pic"],
        format!(
            "https://image.invalid/poster.jpg@Headers={}",
            json!({"User-Agent":UA})
        )
    );
    let qian = f
        .source
        .call("category", &json!({"tid":"/qian/"}), &mut req)
        .await
        .unwrap();
    assert_eq!(
        qian["list"][0],
        json!({"vod_id":"/film/1.html","vod_name":"《抢先片》尾巴","vod_pic":"","vod_remarks":""})
    );
    f.source
        .call(
            "category",
            &json!({"tid":"/film/","extend":{"cateId":"/film/2024/"}}),
            &mut req,
        )
        .await
        .unwrap();
    let search = f
        .source
        .call("search", &json!({"key":"中文 & +"}), &mut req)
        .await
        .unwrap();
    assert_eq!(search["list"][0]["vod_name"], "《分类电影》后缀");
    let seen = f.state.seen.lock().unwrap();
    assert_eq!(seen[1].1, "/film/index_2.html");
    assert_eq!(seen[2].1, "/qian/");
    assert_eq!(seen[3].1, "/film/2024/");
    assert_eq!(seen[4].1, "/e/search/index.php");
    assert_eq!(
        seen[4].2,
        BTreeMap::from([
            ("show".into(), "title".into()),
            ("tempid".into(), "1".into()),
            ("tbname".into(), "article".into()),
            ("mid".into(), "1".into()),
            ("dopost".into(), "search".into()),
            ("submit".into(), "".into()),
            ("keyboard".into(), "中文 & +".into())
        ])
    );
    drop(seen);
    f.clean();
}
#[tokio::test]
async fn detail_preserves_order_decodes_labels_and_keeps_original_player_branches() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut req = f.request(&cancel);
    let detail = f
        .source
        .call("detail", &json!({"ids":["/film/1.html"]}), &mut req)
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_name"], "详情标题");
    assert_eq!(vod["vod_play_from"], "新6V");
    assert_eq!(vod["vod_content"], "");
    assert_eq!(
        vod["vod_play_url"],
        format!("第一集.mkv${ED2K}#磁力 片${MAGNET}")
    );
    let count = f.count();
    req.remaining = 0;
    for (id, parse) in [
        (ED2K, 0),
        (MAGNET, 1),
        ("tvbox://xg/opaque", 0),
        ("https://media.invalid/a.mp4?sig=a%2Fb+c", 1),
    ] {
        let out = f
            .source
            .call("player", &json!({"id":id}), &mut req)
            .await
            .unwrap();
        assert_eq!(out["url"], id);
        assert_eq!(out["parse"], parse);
        assert_eq!(out["playUrl"], "");
        if parse == 1 {
            assert_eq!(
                serde_json::from_str::<Value>(out["header"].as_str().unwrap()).unwrap(),
                json!({"User-Agent":UA})
            );
        } else {
            assert!(out.get("header").is_none());
        }
    }
    assert_eq!(f.count(), count);
    req.remaining = 128;
    f.fault("no-links");
    assert_eq!(
        f.source
            .call("detail", &json!({"ids":["/film/1.html"]}), &mut req)
            .await
            .unwrap()["list"][0]["vod_play_url"],
        ""
    );
    f.clean();
}
#[tokio::test]
async fn invalid_inputs_unknown_actions_cross_origin_and_static_page_two_do_not_request() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut req = f.request(&cancel);
    for (method, params) in [
        ("homeVideo", json!({})),
        ("unknown", json!({})),
        ("home", json!({"filter":1})),
        ("category", json!({"tid":"/film/","filter":1})),
        ("category", json!({"tid":"https://evil.invalid/film/"})),
        ("category", json!({"tid":"/single.html","pg":2})),
        ("category", json!({"tid":"/film/","pg":0})),
        ("category", json!({"tid":"/film/{year}/","extend":[]})),
        (
            "category",
            json!({"tid":"/film/{year}/","extend":{"year":"https://evil.invalid/"}}),
        ),
        ("search", json!({"key":"片","pg":2})),
        ("search", json!({"key":"x".repeat(MAX_KEY+1)})),
        ("detail", json!({"ids":["file:///private"]})),
        ("detail", json!({"ids":[123]})),
        ("player", json!({"id":"file:///private"})),
        ("player", json!({"id":"https://user:pass@host/a"})),
        ("player", json!({"id":"https://host/a#fragment"})),
        ("player", json!({"id":"magnet:?xt=x$inject"})),
    ] {
        assert!(
            f.source.call(method, &params, &mut req).await.is_err(),
            "{method} {params}"
        );
    }
    assert_eq!(f.count(), 0);
    f.clean();
}
#[tokio::test]
async fn response_budgets_schema_redirect_cancellation_timeout_and_credentials() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut req = f.request(&cancel);
    let headers = req.headers.clone();
    let origin = req.header_origin.clone();
    for fault in [
        "oversize",
        "bad-utf8",
        "challenge",
        "missing",
        "too-many",
        "cross-card",
        "redirect",
    ] {
        f.fault(fault);
        assert!(
            f.source
                .call("category", &json!({"tid":"/film/"}), &mut req)
                .await
                .is_err(),
            "{fault}"
        );
        assert_eq!(req.headers, headers);
        assert_eq!(req.header_origin, origin);
    }
    for fault in ["bad-percent", "too-many-episodes"] {
        f.fault(fault);
        assert!(
            f.source
                .call("detail", &json!({"ids":["/film/1.html"]}), &mut req)
                .await
                .is_err(),
            "{fault}"
        );
    }
    let count = f.count();
    req.remaining = 0;
    assert!(
        f.source
            .call("home", &json!({}), &mut req)
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    assert_eq!(f.count(), count);
    req.remaining = 128;
    f.fault("delay");
    req.timeout = 0.02;
    assert!(f.source.call("home", &json!({}), &mut req).await.is_err());
    req.timeout = 2.0;
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            cancel.cancel();
        }
    });
    assert!(
        f.source
            .call("home", &json!({}), &mut req)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    task.await.unwrap();
    assert_eq!(req.headers, headers);
    assert_eq!(req.header_origin, origin);
    f.clean();
}
