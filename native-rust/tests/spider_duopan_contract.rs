use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{Html, IntoResponse},
    routing::any,
};
use crayon_core::{
    accounts::{Accounts, Provider},
    http::Net,
    spider::Spider,
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Call {
    path: String,
    query: Value,
    headers: HeaderMap,
    method: Method,
    body: Value,
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
const HOME: &str = r#"<ul class="grid-items"><li><a href="/index.php/vod/type/id/1.html" title="电影">忽略文字</a></li><li><a href="/index.php/vod/type/id/26.html" title="精选"></a></li><li><a href="/other/2" title="不是分类"></a></li></ul><div class="module-item"><div class="module-item-titlebox"><a href="/index.php/vod/detail/id/1.html" title="影片标题"></a></div><div class="module-item-pic"><img data-src="/poster.jpg"></div><div class="module-item-text">更新 01</div></div>"#;
const DETAIL: &str = r#"<div class="video-info-header"><h1 class="page-title">本地片名</h1><a class="tag-link">剧情</a><div class="tag-link"><a>大陆</a><a>美国</a></div></div><div class="module-item-pic"><img data-src="https://img.doubanio.com/view/photo.jpg"></div><p class="sqjj_a">内容 <b>简介</b></p><section><span>导演</span><div class="video-info-item"><a>导演甲</a><a>导演乙</a></div></section><section><span>主演</span><div class="video-info-item"><a>演员甲</a></div></section><section><span>年代</span><div class="video-info-item"><a>2025</a></div></section><section><span>备注</span><div class="video-info-item"><a>全集</a></div></section><div class="module-row-text" data-clipboard-text="https://drive.uc.cn/s/u-share?passcode=u%2Bv"></div><div class="module-row-text" data-clipboard-text="https://pan.quark.cn/s/q-one?pwd=a%2Bb"></div><div class="module-row-text" data-clipboard-text="https://pan.quark.cn/s/q-two"></div><div class="module-row-text" data-clipboard-text="https://pan.quark.cn/s/q-ignored"></div><div class="module-row-text" data-clipboard-text="https://unknown.invalid/s/no-request"></div>"#;
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let app=Router::new().fallback(any({let calls=calls.clone();move |method:Method,uri:Uri,headers:HeaderMap,bytes:Bytes| {let calls=calls.clone();async move {
            let query=url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).map(|(key,value)|(key.into_owned(),json!(value))).collect::<serde_json::Map<_,_>>();
            let body:Value=serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            calls.lock().unwrap().push(Call{path:uri.path().into(),query:json!(query),headers,method,body:body.clone()});
            let path=uri.path();
            if path=="/" || path.starts_with("/index.php/vod/show/") {return Html(HOME).into_response()}
            if path.starts_with("/index.php/vod/search/wd/") {return Html(r#"<div class="module-search-item"><div class="video-info-header"><a href="/index.php/vod/detail/id/1.html" title="搜索结果"></a><a class="video-serial">全12集</a></div><div class="module-item-pic"><img data-src="/search.jpg"></div></div>"#).into_response()}
            match path {
                "/index.php/vod/detail/id/1.html"=>Html(DETAIL.to_owned()).into_response(),
                "/index.php/vod/detail/id/empty.html"=>Html("<h1>没有分享</h1>".to_owned()).into_response(),
                "/index.php/vod/detail/id/bad-share.html"=>Html(r#"<div class="module-row-text" data-clipboard-text="https://pan.quark.cn.evil.invalid/s/share"></div>"#.to_owned()).into_response(),
                "/index.php/vod/detail/id/many.html"=>Html(r#"<div class="module-row-text" data-clipboard-text="https://pan.quark.cn/s/share"></div>"#.repeat(20_001)).into_response(),
                "/index.php/vod/detail/id/redirect.html"=>(StatusCode::FOUND,[("location","http://127.0.0.1:1/private")],"").into_response(),
                "/index.php/vod/detail/id/slow.html"=>{tokio::time::sleep(Duration::from_secs(2)).await;Html(DETAIL.to_owned()).into_response()},
                "/quark/share/sharepage/token"|"/uc/share/sharepage/token"=>axum::Json(json!({"status":200,"code":0,"data":{"stoken":"private-share-token"}})).into_response(),
                "/quark/share/sharepage/detail"|"/uc/share/sharepage/detail"=>axum::Json(json!({"status":200,"code":0,"metadata":{"_total":1},"data":{"list":[{"fid":format!("{}-video",query["pwd_id"].as_str().unwrap()),"file_name":"剧集01.mp4","share_fid_token":"private-file-token"}],"share":{"title":"网盘标题"}}})).into_response(),
                _=>(StatusCode::NOT_FOUND,"fixture missing").into_response()
            }
        }}}));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        store.allow_loopback_account_origin(&base).unwrap();
        let accounts = Accounts::new(store.clone());
        accounts
            .set_primary(Provider::Quark, "__pus=quark-private")
            .unwrap();
        accounts
            .set_primary(Provider::Uc, "__pus=uc-private")
            .unwrap();
        Self {
            base,
            calls,
            spider: Spider::new(store, Net::new().unwrap()),
            task,
            _dir: dir,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"duopan-fixture","spiderClass":"com.github.catvod.spider.Duopan","native":{"baseUrl":self.base,"quarkBaseUrl":format!("{}/quark/",self.base),"ucBaseUrl":format!("{}/uc/",self.base)},"header":{"Cookie":"private-subscription","Authorization":"private-subscription","X-Private":"private-subscription"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
}

#[tokio::test]
async fn home_filters_category_segments_and_search_encoding_match_installed_html_protocol() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"1","type_name":"电影"},{"type_id":"26","type_name":"精选"}])
    );
    assert_eq!(home["list"][0]["vod_name"], "影片标题");
    assert_eq!(home["list"][0]["vod_pic"], format!("{}/poster.jpg", f.base));
    let filters = home["filters"].as_object().unwrap();
    assert_eq!(
        filters.keys().cloned().collect::<Vec<_>>(),
        ["1", "2", "26", "3", "4", "5"]
    );
    let film_year = filters["1"]
        .as_array()
        .unwrap()
        .iter()
        .find(|value| value["key"] == "year")
        .unwrap();
    assert_eq!(
        &film_year["value"].as_array().unwrap()[0..5],
        &[
            json!({"n":"全部","v":""}),
            json!({"n":"2026","v":"2026"}),
            json!({"n":"2025","v":"2025"}),
            json!({"n":"2025","v":"2025"}),
            json!({"n":"2024","v":"2024"})
        ]
    );
    assert_eq!(
        filters["26"][0]["value"][1],
        json!({"n":"高分电影","v":"29"})
    );
    let category=f.call("category",json!({"tid":"1","pg":"3","extend":{"cateId":"12","class":"动作/冒险","area":"大陆","lang":"国语","year":"2025","by":"time"}})).await.unwrap();
    assert_eq!(category["list"][0]["vod_remarks"], "更新 01");
    assert!(category.get("pagecount").is_none());
    let search = f
        .call("search", json!({"key":"中文 +&/#?","pg":1}))
        .await
        .unwrap();
    assert_eq!(search["list"][0]["vod_remarks"], "全12集");
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[1].path,
        "/index.php/vod/show/id/12/page/3/class/%E5%8A%A8%E4%BD%9C%2F%E5%86%92%E9%99%A9/area/%E5%A4%A7%E9%99%86/lang/%E5%9B%BD%E8%AF%AD/year/2025/by/time.html"
    );
    assert_eq!(
        calls[2].path,
        "/index.php/vod/search/wd/%E4%B8%AD%E6%96%87+%2B%26%2F%23%3F.html"
    );
    assert!(calls.iter().all(|call| call.query == json!({})
        && call.method == Method::GET
        && call.headers.get("cookie").is_none()
        && call.headers.get("authorization").is_none()
        && call.headers.get("x-private").is_none()
        && call.headers["referer"] == format!("{}/", f.base)));
}

#[tokio::test]
async fn detail_groups_two_shares_per_provider_and_preserves_native_targets_and_metadata() {
    let f = Fixture::new().await;
    let detail = f
        .call("detail", json!({"ids":["/index.php/vod/detail/id/1.html"]}))
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_name"], "本地片名");
    assert_eq!(vod["type_name"], "剧情");
    assert_eq!(vod["vod_area"], "大陆,美国");
    assert_eq!(vod["vod_actor"], "演员甲");
    assert_eq!(vod["vod_director"], "导演甲,导演乙");
    assert_eq!(vod["vod_year"], "2025");
    assert_eq!(vod["vod_remarks"], "全集");
    assert_eq!(vod["vod_content"], "内容 简介");
    assert!(
        vod["vod_pic"]
            .as_str()
            .unwrap()
            .contains("@Referer=https://movie.douban.com/@User-Agent=")
    );
    let flags = vod["vod_play_from"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    let lines = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    assert_eq!(flags.len(), 6);
    assert_eq!(flags.len(), lines.len());
    assert!(flags[0].contains("夸克") && flags[4].contains("UC"));
    let player = f
        .call(
            "player",
            json!({"flag":flags[0],"id":lines[0].split_once('$').unwrap().1}),
        )
        .await
        .unwrap();
    assert_eq!(player["nativeMedia"]["provider"], "quark");
    assert_eq!(player["nativeMedia"]["fileId"], "q-one-video");
    assert!(!detail.to_string().contains("private"));
    assert!(!player.to_string().contains("private"));
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 7);
    let tokens = calls
        .iter()
        .filter(|call| call.path.ends_with("/token"))
        .collect::<Vec<_>>();
    assert_eq!(
        tokens
            .iter()
            .map(|call| call.body["pwd_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["q-one", "q-two", "u-share"]
    );
    assert_eq!(tokens[0].body["passcode"], "a+b");
    assert_eq!(tokens[2].body["passcode"], "u+v");
    for call in calls.iter().skip(1) {
        assert_eq!(
            call.headers["cookie"],
            if call.path.starts_with("/quark/") {
                "__pus=quark-private"
            } else {
                "__pus=uc-private"
            }
        );
        assert!(
            call.headers.get("authorization").is_none() && call.headers.get("x-private").is_none()
        );
    }
}

#[tokio::test]
async fn object_and_json_string_ext_initialize_before_discovery_requests() {
    let f = Fixture::new().await;
    let ext = json!({"site":"http://127.0.0.1:1","site_urls":[f.base]});
    for (key, ext) in [
        ("object-ext", ext.clone()),
        ("string-ext", json!(ext.to_string())),
    ] {
        let mut site = f.site();
        site["key"] = json!(key);
        site["native"].as_object_mut().unwrap().remove("baseUrl");
        site["ext"] = ext;
        let initialized = f
            .spider
            .call(&site, "init", json!({}), 5.0, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(initialized["initialized"], true);
        let home = f
            .spider
            .call(&site, "home", json!({}), 5.0, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(home["list"][0]["vod_name"], "影片标题");
    }
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call.path == "/"));
}

#[tokio::test]
async fn ext_site_lists_override_site_but_plain_ext_is_ignored_and_native_override_wins() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["key"] = json!("duopan-ext");
    site["native"].as_object_mut().unwrap().remove("baseUrl");
    site["ext"] = json!(
        json!({"site":"http://127.0.0.1:1","site_urls":[format!("{}/missing/",f.base),f.base]})
            .to_string()
    );
    f.spider
        .call(&site, "home", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    f.spider
        .call(&site, "home", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    let mut site = f.site();
    site["key"] = json!("duopan-native");
    site["ext"] = json!("http://127.0.0.1:1/private");
    f.spider
        .call(&site, "home", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|call| call.path.as_str())
            .collect::<Vec<_>>(),
        ["/missing/", "/", "/", "/"]
    );
}

#[tokio::test]
async fn invalid_inputs_no_shares_budget_redirect_and_cancellation_never_create_fake_media() {
    let f = Fixture::new().await;
    for (method, params) in [
        ("search", json!({"key":"x","pg":2})),
        ("search", json!({"key":[]})),
        ("search", json!({"key":"x\n"})),
        ("category", json!({"tid":"../private"})),
        ("category", json!({"tid":"1","extend":{"class":".."}})),
        ("category", json!({"tid":"1","extend":{"area":[]}})),
        ("detail", json!({"ids":["http://127.0.0.1:1/private"]})),
        ("detail", json!({"ids":["/index.php/vod/../../private"]})),
        ("detail", json!({"ids":["file:///private"]})),
    ] {
        assert!(f.call(method, params).await.is_err(), "{method}");
    }
    assert!(f.calls.lock().unwrap().is_empty());
    for name in ["empty", "bad-share"] {
        let result = f
            .call(
                "detail",
                json!({"ids":[format!("/index.php/vod/detail/id/{name}.html")]}),
            )
            .await
            .unwrap();
        assert_eq!(result["list"], json!([]));
        assert!(!result.to_string().contains("10086"));
    }
    assert!(
        f.call(
            "detail",
            json!({"ids":["/index.php/vod/detail/id/many.html"]})
        )
        .await
        .is_err()
    );
    assert!(
        f.call(
            "detail",
            json!({"ids":["/index.php/vod/detail/id/redirect.html"]})
        )
        .await
        .is_err()
    );
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        later.cancel()
    });
    assert!(
        tokio::time::timeout(
            Duration::from_secs(1),
            f.spider.call(
                &f.site(),
                "detail",
                json!({"ids":["/index.php/vod/detail/id/slow.html"]}),
                5.0,
                &cancel
            )
        )
        .await
        .unwrap()
        .is_err()
    );
    assert_eq!(f.calls.lock().unwrap().len(), 5);
}
