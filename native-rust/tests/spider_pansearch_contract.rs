use axum::{
    Router,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use crayon_core::{
    http::Net,
    spider::{Spider, native_manifest},
    storage::Store,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Call {
    path: String,
    query: Vec<(String, String)>,
    headers: HeaderMap,
    method: Method,
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let app=Router::new().fallback(any({let calls=calls.clone(); let base=base.clone(); move|method:Method,uri:Uri,headers:HeaderMap|{let calls=calls.clone();let base=base.clone();async move{ let query=url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).map(|(k,v)|(k.into_owned(),v.into_owned())).collect::<Vec<_>>(); let keyword=query.iter().find(|(k,_)|k=="keyword").map(|(_,v)|v.as_str()).unwrap_or_default();
 calls.lock().unwrap().push(Call{path:uri.path().into(),query:query.clone(),headers,method});
 if uri.path()=="/ali/v2/share_link/get_share_token"{return axum::Json(json!({"share_token":"fixture-share"})).into_response();}
 if uri.path()=="/ali/v2/file/get_share_link_video_preview_play_info"{return axum::Json(json!({"video_preview_play_info":{"live_transcoding_task_list":[{"template_id":"SD","url":format!("{base}/ali/media/root.m3u8")}],"live_transcoding_subtitle_task_list":[]}})).into_response();}
 if uri.path()=="/ali/media/root.m3u8"{return "#EXTM3U\n#EXTINF:10,\nsegment.ts\n#EXT-X-ENDLIST\n".into_response();}
 if uri.path()=="/"{let n=calls.lock().unwrap().iter().filter(|x|x.path=="/").count();return format!("<html><script id=\"__NEXT_DATA__\" type=\"application/json\">{{\"buildId\":\"build-{n}\"}}</script></html>").into_response();}
 if keyword=="bad-json" {return "private response".into_response();}
 if keyword=="wrong-array" {return axum::Json(json!({"pageProps":{"data":{"data":{}}}})).into_response();}
 if keyword=="forbidden"{return (StatusCode::FORBIDDEN,"private response").into_response();}
 if keyword=="too-many"{return axum::Json(json!({"pageProps":{"data":{"data":vec![json!({"content":"a"});20001]}}})).into_response();}
 axum::Json(json!({"pageProps":{"data":{"data":[{"content":"<b>片名 &amp; #$😀</b>\n<a href=\"https://www.alipan.com/s/a?x=1&amp;y=2\">first</a><a href=\"https://www.alipan.com/s/b\">second</a>","time":"2026-12-05","image":"https://cover.invalid/a.jpg"},{"content":"<i>外站也保留</i>\n<a href=\"https://other.invalid/item\">x</a>"},{"content":"无链接"}]}}})).into_response()
 }}}));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let spider = Spider::new(
            Arc::new(Store::open(folder.path()).unwrap()),
            Net::new().unwrap(),
        );
        Self {
            base,
            calls,
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"pansearch-fixture","spiderClass":"com.github.catvod.spider.PanSearch","native":{"baseUrl":format!("{}/",self.base),"aliBaseUrl":format!("{}/ali/",self.base)},"header":{"Authorization":"site-private","Cookie":"site-private","X-Private":"site-private","User-Agent":"evil-agent"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
}
#[tokio::test]
async fn pansearch_manifest_inherits_only_ali_detail_and_player() {
    let f = Fixture::new().await;
    let m = native_manifest(&f.site()).expect("PanSearch must be implemented");
    assert_eq!(m["id"], "pansearch");
    assert_eq!(m["liveVerified"], false);
    assert_eq!(
        m["capabilities"],
        json!(["init", "search", "detail", "player", "destroy"])
    );
    for method in ["home", "homeVideo", "category"] {
        assert!(f.call(method, json!({})).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn pansearch_fetches_fresh_build_and_encodes_keyword_with_public_headers() {
    let f = Fixture::new().await;
    let keyword = "庆余年 &+#😀";
    let result = f
        .call("search", json!({"key":keyword,"quick":true}))
        .await
        .unwrap();
    assert_eq!(
        result["list"][0],
        json!({"vod_id":"https://www.alipan.com/s/a?x=1&y=2","vod_name":"片名 &amp; #$😀","vod_pic":"https://cover.invalid/a.jpg","vod_remarks":"2026-12-05"})
    );
    assert_eq!(result["list"][1]["vod_id"], "https://other.invalid/item");
    assert_eq!(result["list"][2]["vod_id"], "");
    assert!(result.get("page").is_none());
    f.call("search", json!({"key":"second"})).await.unwrap();
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[1].path, "/_next/data/build-1/search.json");
    assert_eq!(calls[3].path, "/_next/data/build-2/search.json");
    assert_eq!(
        calls[1].query,
        vec![
            ("keyword".into(), keyword.into()),
            ("pan".into(), "aliyundrive".into())
        ]
    );
    for c in calls.iter() {
        assert_eq!(c.method, Method::GET);
        assert!(c.headers.get("authorization").is_none());
        assert!(c.headers.get("cookie").is_none());
        assert!(c.headers.get("x-private").is_none());
        assert!(
            c.headers["user-agent"]
                .to_str()
                .unwrap()
                .contains("Chrome/117")
        );
    }
    assert_eq!(calls[1].headers["x-nextjs-data"], "1");
    assert_eq!(calls[1].headers["referer"], format!("{}/", f.base));
}
#[tokio::test]
async fn pansearch_does_not_invent_search_paging() {
    let f = Fixture::new().await;
    assert!(f.call("search", json!({"key":"x","pg":2})).await.is_err());
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn pansearch_rejects_invalid_json_arrays_status_and_item_budget_without_private_body() {
    let f = Fixture::new().await;
    for keyword in ["bad-json", "wrong-array", "forbidden", "too-many"] {
        let error = f
            .call("search", json!({"key":keyword}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private response"));
    }
}
#[tokio::test]
async fn pansearch_default_site_constructs_without_native_override_or_network() {
    let f = Fixture::new().await;
    let site =
        json!({"key":"pansearch-default","spiderClass":"com.github.catvod.spider.PanSearch"});
    f.spider
        .call(&site, "init", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    let player = f
        .spider
        .call(
            &site,
            "player",
            json!({"flag":"阿里原画","id":"share+file"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        player["aliMedia"],
        json!({"kind":"open","shareId":"share","fileId":"file"})
    );
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn pansearch_inherits_ali_internal_media_with_separate_api_root() {
    let f = Fixture::new().await;
    let player = f
        .call("player", json!({"flag":"阿里普画","id":"share+file"}))
        .await
        .unwrap();
    let media = f
        .call("media", json!({"target":player["aliMedia"]}))
        .await
        .unwrap();
    assert!(
        media["hlsManifest"]
            .as_str()
            .unwrap()
            .contains(&format!("{}/ali/media/segment.ts", f.base))
    );
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|call| call.path.starts_with("/ali/")));
    assert!(
        calls
            .iter()
            .all(|call| call.headers.get("authorization").is_none()
                && call.headers.get("cookie").is_none()
                && call.headers.get("x-private").is_none())
    );
}
