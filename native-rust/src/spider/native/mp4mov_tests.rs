use super::*;
use aes::cipher::BlockDecrypt;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, Response, Uri},
    routing::any,
};
use std::{collections::BTreeMap, sync::Mutex as StdMutex};

const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=movie";
const ED2K: &str = "ed2k://|file|episode.mkv|123|0123456789abcdef0123456789abcdef|/";

type ObservedRequest = (Method, String, BTreeMap<String, String>);

#[derive(Default)]
struct StateData {
    fault: StdMutex<String>,
    seen: StdMutex<Vec<ObservedRequest>>,
    failures: StdMutex<Vec<String>>,
}
struct Fixture {
    site: Value,
    source: Mp4Mov,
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
        let site = json!({"spiderClass":"com.github.catvod.spider.Mp4Mov","ext":base,"header":{"Cookie":"private","Authorization":"private","X-Private":"private"}});
        let state = Arc::new(StateData::default());
        let router = Router::new()
            .fallback(any(handle))
            .with_state(state.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            source: Mp4Mov::new(&site).unwrap(),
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
    "<li><a href='/movie/1.html'><h2>前缀《目录电影》后缀</h2><img data-original='https://image.invalid/movie.jpg'></a><span class='update_time'>更新</span></li>".into()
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
        .push((method.clone(), uri.path().into(), form.clone()));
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
        if uri.path() == "/search/" {
            if method != Method::POST
                || headers
                    .get("content-type")
                    .is_none_or(|v| v != "application/x-www-form-urlencoded")
            {
                failures.push("search was not form POST".into());
            }
            if form.keys().map(String::as_str).collect::<Vec<_>>() != ["p", "t", "wd"] {
                failures.push("wrong search fields".into());
            }
        } else if method != Method::GET {
            failures.push("page was not GET".into());
        }
    }
    let fault = state.fault.lock().unwrap().clone();
    if fault == "delay" {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    if fault == "redirect" {
        return Response::builder()
            .status(302)
            .header("location", "http://localhost:9/forbidden")
            .body(Body::empty())
            .unwrap();
    }
    let page = if fault == "oversize" {
        "x".repeat(MAX_RESPONSE + 1)
    } else if fault == "challenge" {
        "<title>Just a moment</title><form id='challenge-form'></form>".into()
    } else if fault == "missing" {
        "<html>unrecognized page</html>".into()
    } else if uri.path() == "/movie/1.html" {
        format!(
            "<div class='pic'><img src='https://image.invalid/detail.jpg'></div><div class='article-header'><h1>详情标题</h1></div><ul class='breadcrumb'><li>首页</li><li>电视剧</li></ul><ul class='down-list'><li><a href='{MAGNET}' title='第一集'>一</a></li><li><a href='{ED2K}' title='第二集'>二</a></li></ul><ul class='down-list'><li><a href='{MAGNET}' title='备用'>备</a></li></ul>"
        )
    } else if uri.path().starts_with("/list/99-") {
        "<div id='list_dy'><ul><li><a href='/movie/1.html'>前缀《新电影》后缀</a><span class='time'>今天</span></li></ul></div>".into()
    } else {
        let cards = if fault == "too-many" {
            card().repeat(MAX_ITEMS + 1)
        } else if fault == "cross-card" {
            card().replace("/movie/1.html", "https://evil.invalid/movie.html")
        } else {
            card()
        };
        format!("<div id='list_all'><ul>{cards}</ul></div>")
    };
    let bytes = if fault == "bad-utf8" {
        vec![0xff]
    } else {
        page.into_bytes()
    };
    Response::builder()
        .status(200)
        .header("content-type", "text/html; charset=utf-8")
        .header("set-cookie", "not-reused=1; Path=/")
        .body(Body::from(bytes))
        .unwrap()
}
#[test]
fn exact_aes_ecb_timestamp_vector_and_default_root() {
    assert_eq!(
        search_token("1700000000").unwrap(),
        "rx3CByI2iA/KzbIuvX7f3g=="
    );
    assert_eq!(configured_root(&json!({})).unwrap(), DEFAULT_ROOT);
    for raw in [
        "file:///bad",
        "https://user:pass@host/",
        "https://host/?q=1",
        " https://host/",
        "https://host/a\\b",
    ] {
        assert!(configured_root(&json!({"ext":raw})).is_err(), "{raw}");
    }
}
#[tokio::test]
async fn home_category_search_and_exact_post_cipher_contract() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut req = f.request(&cancel);
    let home = f
        .source
        .call("home", &json!({"filter":true}), &mut req)
        .await
        .unwrap();
    assert_eq!(home["class"].as_array().unwrap().len(), 11);
    assert_eq!(
        home["class"][0],
        json!({"type_id":"10","type_name":"电视剧"})
    );
    assert_eq!(home["filters"], json!({}));
    assert_eq!(f.count(), 0);
    let latest = f
        .source
        .call("category", &json!({"tid":"99","pg":"2"}), &mut req)
        .await
        .unwrap();
    assert_eq!(latest["page"], "2");
    assert_eq!(latest["pagecount"], i32::MAX);
    assert_eq!(latest["total"], i32::MAX);
    assert_eq!(latest["limit"], 1);
    assert_eq!(
        latest["list"][0],
        json!({"vod_id":"/movie/1.html","vod_name":"《新电影》后缀","vod_pic":"","vod_remarks":"今天"})
    );
    let category = f
        .source
        .call("category", &json!({"tid":"10","pg":1}), &mut req)
        .await
        .unwrap();
    assert_eq!(
        category["list"][0]["vod_pic"],
        "https://image.invalid/movie.jpg"
    );
    let out = f
        .source
        .call("search", &json!({"key":"中文 & +","pg":3}), &mut req)
        .await
        .unwrap();
    assert_eq!(out["list"][0]["vod_name"], "《目录电影》后缀");
    let seen = f.state.seen.lock().unwrap();
    assert_eq!(seen[0].1, "/list/99-2.html");
    let form = &seen.last().unwrap().2;
    assert_eq!(form["wd"], "中文 & +");
    assert_eq!(form["p"], "3");
    let mut encrypted = STANDARD.decode(&form["t"]).unwrap();
    assert_eq!(encrypted.len(), 16);
    let cipher = aes::Aes128::new_from_slice(SEARCH_KEY).unwrap();
    cipher.decrypt_block(encrypted.as_mut_slice().into());
    let pad = *encrypted.last().unwrap() as usize;
    assert!((1..=16).contains(&pad));
    assert!(encrypted[16 - pad..].iter().all(|b| *b as usize == pad));
    let seconds = std::str::from_utf8(&encrypted[..16 - pad])
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(unix_seconds().unwrap().abs_diff(seconds) < 10);
    drop(seen);
    f.clean();
}
#[tokio::test]
async fn detail_reverses_each_television_list_and_player_keeps_handoff_only() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut req = f.request(&cancel);
    let detail = f
        .source
        .call("detail", &json!({"ids":["/movie/1.html"]}), &mut req)
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_name"], "详情标题");
    assert_eq!(vod["type_name"], "");
    assert_eq!(vod["vod_content"], "");
    assert_eq!(vod["vod_play_from"], "列表1$$$列表2");
    assert_eq!(
        vod["vod_play_url"],
        format!("第二集${ED2K}#第一集${MAGNET}$$$备用${MAGNET}")
    );
    let count = f.count();
    req.remaining = 0;
    for id in [MAGNET, ED2K, "https://media.invalid/a.mp4?sig=a%2Fb+c"] {
        assert_eq!(
            f.source
                .call("player", &json!({"id":id}), &mut req)
                .await
                .unwrap(),
            json!({"url":id,"parse":0,"playUrl":""})
        );
    }
    assert_eq!(f.count(), count);
    f.clean();
}
#[tokio::test]
async fn malformed_inputs_unknown_actions_and_cross_origin_ids_do_not_request() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut req = f.request(&cancel);
    for (method, params) in [
        ("homeVideo", json!({})),
        ("unknown", json!({})),
        ("home", json!({"filter":"true"})),
        ("category", json!({"tid":"../1"})),
        ("category", json!({"tid":"1","pg":0})),
        ("search", json!({"key":""})),
        ("search", json!({"key":"x".repeat(MAX_KEY+1)})),
        ("detail", json!({"ids":["https://evil.invalid/x"]})),
        ("detail", json!({"ids":[123]})),
        ("player", json!({"id":"file:///secret"})),
        ("player", json!({"id":"https://user:pass@host/a"})),
        ("player", json!({"id":"https://host/a#x"})),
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
async fn response_budgets_schema_redirect_timeout_cancel_and_headers_are_enforced() {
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
                .call("category", &json!({"tid":"1"}), &mut req)
                .await
                .is_err(),
            "{fault}"
        );
        assert_eq!(req.headers, headers);
        assert_eq!(req.header_origin, origin);
    }
    let count = f.count();
    req.remaining = 0;
    assert!(
        f.source
            .call("search", &json!({"key":"片"}), &mut req)
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    assert_eq!(f.count(), count);
    req.remaining = 128;
    f.fault("delay");
    req.timeout = 0.02;
    assert!(
        f.source
            .call("category", &json!({"tid":"1"}), &mut req)
            .await
            .is_err()
    );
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
            .call("category", &json!({"tid":"1"}), &mut req)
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
