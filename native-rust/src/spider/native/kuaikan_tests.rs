use super::*;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, Response, Uri},
    routing::any,
};
use rand::{SeedableRng, rngs::StdRng};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

const SESSION_MATERIAL: &str = "0123456789abcdeffedcba9876543210";
const RESPONSE_MATERIAL: &str = "11223344556677889900aabbccddeeff";
fn response_private() -> &'static RsaPrivateKey {
    static KEY: OnceLock<RsaPrivateKey> = OnceLock::new();
    KEY.get_or_init(|| RsaPrivateKey::new(&mut StdRng::seed_from_u64(20261205), 1024).unwrap())
}
#[derive(Default)]
struct FixtureState {
    base: String,
    fault: StdMutex<String>,
    seen: StdMutex<Vec<(String, Value)>>,
    failures: StdMutex<Vec<String>>,
}
struct Fixture {
    state: Arc<FixtureState>,
    site: Value,
    adapter: Kuaikan,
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
        let site = json!({"spiderClass": "com.github.catvod.spider.Kuaikan",
            "header": {"Cookie": "site-cookie=private", "Authorization": "private-auth", "X-Private": "private-header"},
            "native": {"baseUrl": format!("{base}/api/v1/")}});
        let state = Arc::new(FixtureState {
            base,
            ..Default::default()
        });
        let router = Router::new()
            .fallback(any(handle))
            .with_state(state.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let mut adapter = Kuaikan::new(&site).unwrap();
        // Test-only dependency injection leaves production trust roots fixed.
        adapter.response_key = RsaPublicKey::from(response_private());
        Self {
            state,
            site,
            adapter,
            server,
        }
    }
    fn request<'a>(&self, cancel: &'a CancellationToken) -> Request<'a> {
        let request = Request::new(&self.site, 2.0, cancel).unwrap();
        assert_eq!(request.headers["Cookie"], "site-cookie=private");
        assert_eq!(request.headers["Authorization"], "private-auth");
        assert_eq!(request.headers["X-Private"], "private-header");
        request
    }
    fn fault(&self, fault: &str) {
        *self.state.fault.lock().unwrap() = fault.to_owned();
    }
    fn paths(&self) -> Vec<String> {
        self.state
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect()
    }
    fn clean(&self) {
        let failures = self.state.failures.lock().unwrap();
        assert!(failures.is_empty(), "{failures:?}");
    }
    fn token(&self, title: &str, movie: &str, line: &str, url: &str) -> Value {
        json!({"id": general_purpose::URL_SAFE.encode(format!("{title}|{movie}|{line}|{url}"))})
    }
}
fn verify_request(path: &str, headers: &HeaderMap, bytes: &[u8]) -> Result<Value> {
    for name in ["cookie", "authorization", "x-private"] {
        anyhow::ensure!(!headers.contains_key(name), "private header leaked: {name}");
    }
    anyhow::ensure!(
        headers["user-agent"] == "okhttp/5.0.0-alpha.2",
        "wrong user agent"
    );
    anyhow::ensure!(
        headers["content-type"] == "application/json",
        "wrong content type"
    );
    anyhow::ensure!(
        headers["appid"] == APP_ID && headers["version"] == "4",
        "wrong app version"
    );
    let now: u64 = headers["timestamp"].to_str()?.parse()?;
    anyhow::ensure!(seconds()?.abs_diff(now) < 10, "wrong seconds timestamp");
    anyhow::ensure!(
        headers["token"] == digest(&format!("{APP_ID}{SALT}4{now}notice")),
        "wrong header token"
    );
    let envelope: Value = serde_json::from_slice(bytes)?;
    let key = RsaPrivateKey::from_pkcs8_der(&decode64(REQUEST_PRIVATE_KEY, 4096)?)?;
    let material = recover_material(
        &RsaPublicKey::from(&key),
        envelope["ticket"].as_str().context("ticket missing")?,
    )?;
    anyhow::ensure!(
        material
            == if path.ends_with("/user/login.do") {
                BOOT
            } else {
                SESSION_MATERIAL
            },
        "wrong request AES material"
    );
    let (key, iv) = material_parts(&material)?;
    let inner = parse_json(&decrypt(
        envelope["body"].as_str().context("body missing")?,
        key,
        iv,
    )?)?;
    anyhow::ensure!(
        inner["appId"] == APP_ID && inner["timestamp"] == now,
        "wrong inner timestamp or appId"
    );
    let raw = match path {
        "/api/v1/user/login.do" => format!("{BOOT}{APP_ID}{SALT}{now}notice"),
        "/api/v1/user/config.do" => {
            let um = inner["umId"].as_str().context("missing umId")?;
            anyhow::ensure!(
                um.len() == 32
                    && um
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "wrong umId"
            );
            anyhow::ensure!(inner["adv"] == 0 && inner["nav"] == 0, "wrong config flags");
            format!("{APP_ID}{SALT}00{um}{now}notice")
        }
        _ => {
            let fields = match path {
                "/api/v1/user/genres.do" => String::new(),
                "/api/v1/user/genre/115.do" => {
                    anyhow::ensure!(inner["id"] == 115, "wrong recommendation id");
                    "115".to_owned()
                }
                "/api/v1/search/category.do" => {
                    anyhow::ensure!(inner["tid"].is_number(), "filter tid must be numeric");
                    text(&inner["tid"])
                }
                "/api/v1/search/video.do" => {
                    anyhow::ensure!(
                        inner["pageSize"] == 18 && inner["typeId"].is_string(),
                        "wrong category wire types"
                    );
                    format!(
                        "{}18{}{}{}{}",
                        inner["page"],
                        text(&inner["typeId"]),
                        inner["tagId"],
                        inner["areaId"],
                        inner["yearId"]
                    )
                }
                "/api/v1/search/page.do" => {
                    anyhow::ensure!(
                        inner["page"] == 1 && inner["pageSize"] == 12,
                        "wrong search page"
                    );
                    format!("112{}", text(&inner["keyword"]))
                }
                "/api/v1/video/play/movie_7.do" => {
                    anyhow::ensure!(inner["id"] == "movie_7", "wrong detail id");
                    "movie_7".to_owned()
                }
                "/analysis/fail" | "/analysis/success" | "/analysis/unsafe" | "/analysis/fail2" => {
                    format!(
                        "{}{}{}",
                        text(&inner["id"]),
                        text(&inner["title"]),
                        text(&inner["url"])
                    )
                }
                _ => bail!("unexpected path {path}"),
            };
            format!("{APP_ID}{SALT}{fields}{now}notice")
        }
    };
    anyhow::ensure!(
        inner["sign"] == digest(&raw),
        "wrong body signature at {path}"
    );
    Ok(inner)
}
fn sealed(payload: &Value) -> Value {
    let (key, iv) = material_parts(RESPONSE_MATERIAL).unwrap();
    json!({"ticket": general_purpose::STANDARD.encode(response_private().sign(Pkcs1v15Sign::new_unprefixed(), RESPONSE_MATERIAL.as_bytes()).unwrap()),
        "body": encrypt(&serde_json::to_vec(payload).unwrap(), key, iv)})
}
async fn handle(
    State(state): State<Arc<FixtureState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response<Body> {
    let path = uri.path();
    if method != Method::POST {
        state
            .failures
            .lock()
            .unwrap()
            .push("wrong HTTP method".into());
        return Response::builder().status(500).body(Body::empty()).unwrap();
    }
    let inner = match verify_request(path, &headers, &bytes) {
        Ok(inner) => inner,
        Err(error) => {
            state.failures.lock().unwrap().push(error.to_string());
            return Response::builder().status(500).body(Body::empty()).unwrap();
        }
    };
    state.seen.lock().unwrap().push((path.to_owned(), inner));
    let fault = state.fault.lock().unwrap().clone();
    if path == "/analysis/fail" && fault == "transport" {
        return Response::builder().status(503).body(Body::empty()).unwrap();
    }
    if path == "/analysis/fail" && fault == "delay-analysis" {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if fault == "delay" && path.ends_with("/115.do") {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if fault == "redirect" && path.ends_with("/115.do") {
        return Response::builder()
            .status(307)
            .header("location", "http://127.0.0.1:9/steal")
            .body(Body::empty())
            .unwrap();
    }
    let payload = match path {
        "/api/v1/user/login.do" => json!({"duration": 3600, "data": SESSION_MATERIAL}),
        "/api/v1/user/config.do" => {
            let base = &state.base;
            json!({"data": {"newAnalysis": [
                {"id": "line", "analyses": [{"url": format!("{base}/analysis/fail")}, {"url": format!("{base}/analysis/success")}]},
                {"id": "unsafe", "analyses": [{"url": if fault == "private-config" { "http://127.0.0.1:9/private".to_owned() } else { format!("{base}/analysis/unsafe") }}]},
                {"id": "denied", "analyses": [{"url": format!("{base}/analysis/fail")}, {"url": format!("{base}/analysis/fail2")}]}
            ]}})
        }
        "/api/v1/user/genres.do" => {
            if fault == "schema" {
                json!({"genres": {}})
            } else {
                json!({"genres": [{"typeId": 7, "name": "电影"}, {"typeId": 8, "name": "剧集"}]})
            }
        }
        "/api/v1/search/category.do" => {
            json!({"tags": [{"id": 1, "name": "喜剧"}], "areas": [{"id": 2, "name": "中国"}], "years": [{"id": 3, "name": "2026"}]})
        }
        "/api/v1/user/genre/115.do" => json!({"subGenres": [
            {"template": 0, "video": [{"invalid": true}]},
            {"template": 1, "video": [{"id": "movie_7", "name": "推荐片", "pic": "https://img.example/7.jpg", "progress": "更新中"}]}]}),
        "/api/v1/search/video.do" => {
            json!({"count": 41, "results": [{"id": 7, "name": "分类片", "pic": "", "progress": "完结"}]})
        }
        "/api/v1/search/page.do" => {
            json!({"results": [{"id": "movie_7", "name": "搜索片", "pic": "https://img.example/7.jpg"}]})
        }
        "/api/v1/video/play/movie_7.do" => {
            let lines = json!([{"id": "line", "name": "线路一", "episodes": [{"title": "第$1#集", "url": "https://video.example/watch/7?token=a%2Fb"}]},
                {"id": "direct", "name": "直链", "episodes": [{"title": "正片", "url": "https://cdn.example/7.m3u8?sig=a%2Fb"}]}]);
            json!({"data": {"id": "movie_7", "name": "详情片", "pic": "https://img.example/7.jpg", "year": 2026,
                "progress": "全集", "actor": "演员", "director": "导演", "content": "  简介  ",
                "newPlayback": encrypt(&serde_json::to_vec(&lines).unwrap(), PLAY_KEY, PLAY_IV)}})
        }
        "/analysis/fail" | "/analysis/fail2" => json!({"msg": "failed", "code": 1}),
        "/analysis/success" => {
            json!({"msg": "success", "code": 0, "url": "https://cdn.example/parsed.m3u8?sig=a%2Fb&expires=123"})
        }
        "/analysis/unsafe" => {
            json!({"msg": "success", "code": 0, "url": "https://cdn.example/parsed.m3u8#fragment"})
        }
        _ => unreachable!(),
    };
    let mut outer = sealed(&payload);
    if path == "/analysis/fail" && fault == "corrupt-analysis" {
        outer["ticket"] = json!("!");
    }
    if path.ends_with("/user/login.do") {
        match fault.as_str() {
            "rsa" => outer["ticket"] = json!(general_purpose::STANDARD.encode(vec![0; 128])),
            "ticket-base64" => outer["ticket"] = json!("!"),
            "body-base64" => outer["body"] = json!("!"),
            "aes" => outer["body"] = json!(general_purpose::STANDARD.encode([0; 16])),
            "json" => {
                let (key, iv) = material_parts(RESPONSE_MATERIAL).unwrap();
                outer["body"] = json!(encrypt(b"{broken", key, iv));
            }
            "session" => outer = sealed(&json!({"duration": 3600, "data": "short"})),
            _ => {}
        }
    }
    Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .body(Body::from(outer.to_string()))
        .unwrap()
}

#[tokio::test]
async fn home_filters_recommendations_and_session_reuse_follow_wire_contract() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    let original_headers = request.headers.clone();
    let original_origin = request.header_origin.clone();
    let home = fixture
        .adapter
        .call("home", &json!({"filter": true}), &mut request)
        .await
        .unwrap();
    assert_eq!(
        home["class"][0],
        json!({"type_id": "7", "type_name": "电影"})
    );
    assert_eq!(home["filters"]["7"][0]["key"], "tagId");
    assert_eq!(
        home["filters"]["8"][2]["value"][0],
        json!({"n": "2026", "v": "3"})
    );
    assert_eq!(home["list"][0]["vod_name"], "推荐片");
    assert_eq!(request.headers, original_headers);
    assert_eq!(request.header_origin, original_origin);
    fixture
        .adapter
        .call("homeVideo", &json!({}), &mut request)
        .await
        .unwrap();
    let paths = fixture.paths();
    assert_eq!(paths.iter().filter(|p| p.ends_with("login.do")).count(), 1);
    assert_eq!(paths.iter().filter(|p| p.ends_with("config.do")).count(), 1);
    assert_eq!(
        paths.iter().filter(|p| p.ends_with("category.do")).count(),
        2
    );
    fixture.clean();
}
#[tokio::test]
async fn home_can_skip_filters_and_expired_sessions_authenticate_again() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    let home = fixture
        .adapter
        .call("home", &json!({"filter": false}), &mut request)
        .await
        .unwrap();
    assert_eq!(home["filters"], json!({}));
    assert!(!fixture.paths().iter().any(|p| p.ends_with("category.do")));
    fixture.adapter.session.lock().await.expires_at = 0;
    fixture
        .adapter
        .call("homeVideo", &json!({}), &mut request)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .paths()
            .iter()
            .filter(|p| p.ends_with("login.do"))
            .count(),
        2
    );
    let seen = fixture.state.seen.lock().unwrap();
    let ids = seen
        .iter()
        .filter(|(p, _)| p.ends_with("config.do"))
        .map(|(_, v)| v["umId"].clone())
        .collect::<Vec<_>>();
    assert_eq!(ids[0], ids[1]);
    fixture.clean();
}
#[tokio::test]
async fn category_preserves_installed_18_request_20_result_pagination_and_search_signatures() {
    let fixture = Fixture::new().await;
    assert_eq!(
        native_manifest(&fixture.site).unwrap()["params"]["search"]["required"],
        json!(["key"])
    );
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    let category = fixture
        .adapter
        .call(
            "category",
            &json!({"tid": "7", "pg": "2", "extend": {"tagId": "1", "areaId": 2, "yearId": "3"}}),
            &mut request,
        )
        .await
        .unwrap();
    assert_eq!(
        (
            category["page"].clone(),
            category["pagecount"].clone(),
            category["limit"].clone(),
            category["total"].clone()
        ),
        (json!(2), json!(3), json!(20), json!(41))
    );
    assert_eq!(category["list"][0]["vod_remarks"], "完结");
    let search = fixture
        .adapter
        .call("search", &json!({"key": "中文 & 演员"}), &mut request)
        .await
        .unwrap();
    assert_eq!(search["list"][0]["vod_name"], "搜索片");
    assert!(search["list"][0].get("vod_remarks").is_none());
    assert_eq!(
        fixture.state.seen.lock().unwrap().last().unwrap().1["keyword"],
        "中文 & 演员"
    );
    fixture.clean();
}
#[tokio::test]
async fn detail_decrypts_nested_playback_and_player_uses_configured_protocol_chain() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    let detail = fixture
        .adapter
        .call("detail", &json!({"ids": ["movie_7"]}), &mut request)
        .await
        .unwrap();
    let video = &detail["list"][0];
    assert_eq!(video["vod_content"], "简介");
    assert_eq!(video["vod_year"], "2026");
    assert_eq!(video["vod_play_from"], "线路一$$$直链");
    let lists = video["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    let (title, token) = lists[0].split_once('$').unwrap();
    assert_eq!(title, "第＄1＃集");
    assert_eq!(
        String::from_utf8(general_purpose::URL_SAFE.decode(token).unwrap()).unwrap(),
        "第$1#集|movie_7|line|https://video.example/watch/7?token=a%2Fb"
    );
    let player = fixture
        .adapter
        .call("player", &json!({"id": token}), &mut request)
        .await
        .unwrap();
    assert_eq!(
        player,
        json!({"parse": 0, "header": {}, "playUrl": "", "url": "https://cdn.example/parsed.m3u8?sig=a%2Fb&expires=123"})
    );
    assert!(
        fixture
            .paths()
            .ends_with(&["/analysis/fail".into(), "/analysis/success".into()])
    );
    let token = lists[1].split_once('$').unwrap().1;
    let direct = fixture
        .adapter
        .call("player", &json!({"id": token}), &mut request)
        .await
        .unwrap();
    assert_eq!(direct["url"], "https://cdn.example/7.m3u8?sig=a%2Fb");
    fixture.clean();
}
#[tokio::test]
async fn explicit_analysis_rejections_allow_only_recognized_direct_media() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    let player = fixture
        .adapter
        .call(
            "player",
            &fixture.token(
                "正片",
                "movie_7",
                "denied",
                "https://cdn.example/a.mp4?sig=untouched",
            ),
            &mut request,
        )
        .await
        .unwrap();
    assert_eq!(player["url"], "https://cdn.example/a.mp4?sig=untouched");
    let error = fixture
        .adapter
        .call(
            "player",
            &fixture.token("正片", "movie_7", "denied", "https://video.example/watch/7"),
            &mut request,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("均未返回成功"));
    fixture.clean();
}
#[tokio::test]
async fn malformed_input_and_control_characters_are_rejected_before_http() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    for (method, params) in [
        ("search", json!({"key": "片", "pg": 2})),
        ("search", json!({"wd": "片"})),
        ("search", json!({"key": "", "wd": "片"})),
        ("detail", json!({"ids": ["../bad"]})),
        ("category", json!({"tid": "7", "extend": {"areaId": "-1"}})),
        ("player", json!({"id": "!"})),
        (
            "player",
            json!({"id": general_purpose::URL_SAFE.encode("a|b|c")}),
        ),
    ] {
        assert!(
            fixture
                .adapter
                .call(method, &params, &mut request)
                .await
                .is_err(),
            "{method} {params}"
        );
    }
    for url in ["https://example/a.mp4\n", "opaque|extra"] {
        assert!(
            fixture
                .adapter
                .call("player", &fixture.token("a", "b", "c", url), &mut request)
                .await
                .is_err(),
            "{url}"
        );
    }
    assert!(fixture.paths().is_empty());
    fixture.clean();
}
#[tokio::test]
async fn opaque_and_custom_scheme_inputs_use_only_configured_analysis_endpoints() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    for raw in [
        "opaque-video-resource",
        "custom-video://source/id?code=a%2Fb",
        "https://page.example/watch#episode",
    ] {
        let result = fixture
            .adapter
            .call(
                "player",
                &fixture.token("正片", "movie_7", "line", raw),
                &mut request,
            )
            .await
            .unwrap();
        assert_eq!(
            result["url"],
            "https://cdn.example/parsed.m3u8?sig=a%2Fb&expires=123"
        );
        assert_eq!(
            fixture.state.seen.lock().unwrap().last().unwrap().1["url"],
            raw
        );
    }
    let before = fixture.paths().len();
    for raw in [
        "file:///a.mp4",
        "ftp://example/a.mp4",
        "https://u:p@example/a.mp4",
        "https://example/a.mp4#fragment",
        "https://example/a\\b.mp4",
    ] {
        assert!(
            fixture
                .adapter
                .call(
                    "player",
                    &fixture.token("正片", "movie_7", "no-analysis", raw),
                    &mut request
                )
                .await
                .is_err(),
            "{raw}"
        );
    }
    assert_eq!(fixture.paths().len(), before);
    fixture.clean();
}
#[tokio::test]
async fn endpoint_transport_decryption_and_timeout_failures_try_the_next_configured_endpoint() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    fixture
        .adapter
        .call("homeVideo", &json!({}), &mut request)
        .await
        .unwrap();
    for fault in ["transport", "corrupt-analysis", "delay-analysis"] {
        fixture.fault(fault);
        request.timeout = if fault == "delay-analysis" { 0.05 } else { 2.0 };
        let result = fixture
            .adapter
            .call(
                "player",
                &fixture.token("正片", "movie_7", "line", "opaque"),
                &mut request,
            )
            .await
            .unwrap();
        assert_eq!(
            result["url"],
            "https://cdn.example/parsed.m3u8?sig=a%2Fb&expires=123"
        );
        assert!(
            fixture
                .paths()
                .ends_with(&["/analysis/fail".into(), "/analysis/success".into()])
        );
    }
    fixture.clean();
}
#[tokio::test]
async fn cancellation_and_total_budget_do_not_continue_to_analysis_backups() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    fixture
        .adapter
        .call("homeVideo", &json!({}), &mut request)
        .await
        .unwrap();
    let original_headers = request.headers.clone();
    fixture.fault("transport");
    request.remaining = 1;
    assert!(
        fixture
            .adapter
            .call(
                "player",
                &fixture.token("正片", "movie_7", "line", "opaque"),
                &mut request
            )
            .await
            .is_err()
    );
    assert_eq!(fixture.paths().last().unwrap(), "/analysis/fail");
    assert_eq!(request.headers, original_headers);
    request.remaining = 128;
    fixture.fault("delay-analysis");
    let cancel_task = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            cancel.cancel();
        }
    });
    let error = fixture
        .adapter
        .call(
            "player",
            &fixture.token("正片", "movie_7", "line", "opaque"),
            &mut request,
        )
        .await
        .unwrap_err();
    cancel_task.await.unwrap();
    assert!(error.to_string().contains("取消"));
    assert_eq!(fixture.paths().last().unwrap(), "/analysis/fail");
    assert_eq!(request.headers, original_headers);
    fixture.clean();
}
#[tokio::test]
async fn rsa_base64_aes_json_and_session_failures_are_explicit() {
    for (fault, expected) in [
        ("rsa", "RSA"),
        ("ticket-base64", "Base64"),
        ("body-base64", "Base64"),
        ("aes", "AES"),
        ("json", "JSON"),
        ("session", "32字节"),
    ] {
        let fixture = Fixture::new().await;
        fixture.fault(fault);
        let cancel = CancellationToken::new();
        let error = fixture
            .adapter
            .call("homeVideo", &json!({}), &mut fixture.request(&cancel))
            .await
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{fault}: {error:#}");
        assert_eq!(fixture.paths(), ["/api/v1/user/login.do"]);
        fixture.clean();
    }
}
#[tokio::test]
async fn configuration_and_response_schema_are_strict() {
    let fixture = Fixture::new().await;
    fixture.fault("private-config");
    let cancel = CancellationToken::new();
    let error = fixture
        .adapter
        .call("home", &json!({}), &mut fixture.request(&cancel))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("私网"));
    assert_eq!(fixture.paths().len(), 2);
    assert!(fixture.adapter.session.lock().await.material.is_empty());
    fixture.fault("schema");
    let error = fixture
        .adapter
        .call("home", &json!({}), &mut fixture.request(&cancel))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("genres"));
    fixture.clean();
}
#[tokio::test]
async fn unsafe_resolved_url_is_never_returned_or_silently_replaced() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let error = fixture
        .adapter
        .call(
            "player",
            &fixture.token("a", "b", "unsafe", "https://cdn.example/a.mp4"),
            &mut fixture.request(&cancel),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("片段")
            || error.to_string().contains("fragment")
            || error.to_string().contains("地址"),
        "{error:#}"
    );
    fixture.clean();
}
#[tokio::test]
async fn cancellation_budget_timeout_and_cross_origin_redirect_keep_headers_restored() {
    let fixture = Fixture::new().await;
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        fixture
            .adapter
            .call("homeVideo", &json!({}), &mut fixture.request(&cancelled))
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(fixture.paths().is_empty());
    let cancel = CancellationToken::new();
    let mut request = fixture.request(&cancel);
    let original = request.headers.clone();
    request.remaining = 0;
    assert!(
        fixture
            .adapter
            .call("homeVideo", &json!({}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    assert_eq!(request.headers, original);
    request.remaining = 128;
    fixture
        .adapter
        .call("homeVideo", &json!({}), &mut request)
        .await
        .unwrap();
    fixture.fault("delay");
    request.timeout = 0.02;
    assert!(
        fixture
            .adapter
            .call("homeVideo", &json!({}), &mut request)
            .await
            .is_err()
    );
    assert_eq!(request.headers, original);
    fixture.fault("redirect");
    request.timeout = 2.0;
    assert!(
        fixture
            .adapter
            .call("homeVideo", &json!({}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("跨域重定向")
    );
    assert_eq!(request.headers, original);
    fixture.clean();
}
#[test]
fn crypto_and_budgets_reject_noncanonical_material_and_invalid_padding() {
    use aes::cipher::{BlockEncrypt, KeyInit};
    assert_eq!(digest("abc"), "900150983cd24fb0d6963f7d28e17f72");
    let aes_key = *b"0123456789abcdef";
    let iv = *b"fedcba9876543210";
    let input = *b"fixed CBC vector";
    let mut first_block = input;
    for (byte, iv) in first_block.iter_mut().zip(iv) {
        *byte ^= iv;
    }
    aes::Aes128::new((&aes_key).into()).encrypt_block((&mut first_block).into());
    let ciphertext = encrypt(&input, &aes_key, &iv);
    assert_eq!(&decode64(&ciphertext, 32).unwrap()[..16], &first_block);
    assert_eq!(decrypt(&ciphertext, &aes_key, &iv).unwrap(), input);
    let key = RsaPublicKey::from(response_private());
    let good = response_private()
        .sign(Pkcs1v15Sign::new_unprefixed(), RESPONSE_MATERIAL.as_bytes())
        .unwrap();
    assert_eq!(
        recover_material(&key, &general_purpose::STANDARD.encode(&good)).unwrap(),
        RESPONSE_MATERIAL
    );
    for bytes in [vec![], good[..127].to_vec(), vec![255; 128], vec![0; 128]] {
        assert!(recover_material(&key, &general_purpose::STANDARD.encode(bytes)).is_err());
    }
    let wrong = response_private()
        .sign(Pkcs1v15Sign::new_unprefixed(), b"short")
        .unwrap();
    assert!(recover_material(&key, &general_purpose::STANDARD.encode(wrong)).is_err());
    assert!(decode64(&"A".repeat(33), 16).is_err());
    assert!(parse_json(&vec![b' '; MAX_JSON + 1]).is_err());
    assert!(array(&json!({"items": vec![Value::Null; MAX_ITEMS + 1]}), "items").is_err());
    assert!(
        required(
            &json!({"name": "x".repeat(MAX_FIELD + 1)}),
            "name",
            MAX_FIELD
        )
        .is_err()
    );
    assert!(material_parts("too short").is_err());
    assert!(material_parts("0123456789abcdeffedcba987654321\n").is_err());
}
#[test]
fn base64_budgets_allow_padding_and_ascii_whitespace_but_bound_all_sizes() {
    for (padded, unpadded, decoded) in [
        ("YQ==", "YQ", b"a".as_slice()),
        ("YWI=", "YWI", b"ab".as_slice()),
        ("YWJj", "YWJj", b"abc".as_slice()),
    ] {
        assert_eq!(decode64(padded, decoded.len()).unwrap(), decoded);
        assert_eq!(decode64(unpadded, decoded.len()).unwrap(), decoded);
    }
    assert_eq!(decode64(" YQ== \r\n", 1).unwrap(), b"a");
    assert_eq!(decode64(" YW Jj\n", 3).unwrap(), b"abc");
    assert_eq!(decode64("", 0).unwrap(), b"");
    for (raw, max, message) in [
        ("YWI=", 1, "解码内容超过大小预算"),
        ("AAAAA", 1, "编码内容超过大小预算"),
        ("     YQ==", 1, "原始内容超过大小预算"),
        ("YQ==", 0, "原始内容超过大小预算"),
    ] {
        assert!(
            decode64(raw, max)
                .unwrap_err()
                .to_string()
                .contains(message),
            "{raw:?} {max}"
        );
    }
    assert!(decode64("YQ==\u{00a0}", 1).is_err());
}
#[test]
fn media_recognition_and_literal_private_endpoints_match_recovered_boundaries() {
    for raw in [
        "https://cdn.example/a.M3U8?sig=x",
        "https://cdn.example/video/tos/abc",
        "https://cdn.example/a?mime_type=video_mp4",
    ] {
        assert!(is_media(raw));
    }
    for raw in [
        "https://page.example/watch",
        "https://page.example/a.html?video=a.mp4",
        "https://page.example/?url=https://cdn.example/a.m3u8",
        "https://page.example/getm3u8?url=http://cdn.example/a.m3u8",
    ] {
        assert!(!is_media(raw));
    }
    for raw in [
        "http://localhost/a",
        "http://127.0.0.2/a",
        "http://10.0.0.1/a",
        "http://169.254.1.1/a",
        "http://[::1]/a",
        "http://[::ffff:127.0.0.1]/a",
        "http://[fe80::1]/a",
    ] {
        assert!(
            reject_private_endpoint(&strict_url(raw).unwrap()).is_err(),
            "{raw}"
        );
    }
    assert!(reject_private_endpoint(&strict_url("https://analysis.example/api").unwrap()).is_ok());
    for raw in [
        "https://example/api#fragment",
        "https://u@example/api",
        "https://example/a\\b",
        " https://example/a",
    ] {
        assert!(Kuaikan::new(&json!({"native": {"baseUrl": raw}})).is_err());
    }
}
