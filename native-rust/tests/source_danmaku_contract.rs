use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crayon_core::source_danmaku::{
    SourceDanmaku, SourceDanmakuEndpoints, SourceDanmakuOptions, SourceDanmakuRequest,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use url::Url;

const XML: &str = "<?xml version=\"1.0\"?><i><d p=\"3.5,1,25,16711680,0,0,0,0\">滚动&amp;文本</d><d p=\"1,5,25,65280,0,0,0,0\">顶部</d><d p=\"2,4,25,255,0,0,0,0\">底部</d></i>";

#[derive(Clone)]
struct Call {
    uri: String,
    headers: HeaderMap,
    method: Method,
    body: Vec<u8>,
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    task: tokio::task::JoinHandle<()>,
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
        let app = Router::new().fallback(any({
            let calls = calls.clone();
            let base = base.clone();
            move |uri: Uri, method: Method, headers: HeaderMap, body: Bytes| {
                let calls = calls.clone();
                let base = base.clone();
                async move {
                    calls.lock().unwrap().push(Call {
                        uri: uri.to_string(),
                        headers,
                        method,
                        body: body.to_vec(),
                    });
                    let query =
                        url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                            .into_owned()
                            .collect::<HashMap<_, _>>();
                    match uri.path() {
                        "/bili" => match query.get("oid").map(String::as_str) {
                            Some("2") => (
                                StatusCode::FOUND,
                                [("location", format!("{base}/capture?token=must-not-follow"))],
                                "redirect",
                            )
                                .into_response(),
                            Some("3") => {
                                tokio::time::sleep(Duration::from_secs(2)).await;
                                XML.into_response()
                            }
                            Some("4") => {
                                "<i><d p=\"invalid,1,25,1\">invalid</d></i>".into_response()
                            }
                            Some("5") => "x".repeat(1025).into_response(),
                            Some("6") => {
                                format!("<i>{}</i>", "<d p=\"1,1,25,1\">x</d>".repeat(50_001))
                                    .into_response()
                            }
                            Some("7") => {
                                (StatusCode::BAD_GATEWAY, "private-response-secret").into_response()
                            }
                            Some("8") => "<i><d p=\"0,1,25,1\">零一</d><d p=\"0.04,5,25,2\">零二</d><d p=\"0.02,4,25,3\">零三</d></i>".into_response(),
                            Some("9") => "<i><d p=\"0,1,25,1\">单条</d></i>".into_response(),
                            Some("24") => "<i><d p=\"0,1,25,1\">混合零</d><d p=\"0.051,1,25,2\">正常</d></i>".into_response(),
                            _ => XML.into_response(),
                        },
                        "/capture" => panic!("source danmaku followed a redirect"),
                        "/qq/base/qvid123" => axum::Json(json!({"segment_index":{"60000":{"segment_name":"segment2"},"0":{"segment_name":"segment1"}}})).into_response(),
                        "/qq/base/traversal" => axum::Json(json!({"segment_index":{"0":{"segment_name":"../capture"}}})).into_response(),
                        "/qq/base/oversized" => axum::Json(json!({"segment_index":(0..257).map(|n|json!({"segment_name":format!("segment{n}")})).collect::<Vec<_>>()})).into_response(),
                        "/qq/segment/qvid123/segment1" => axum::Json(json!({"barrage_list":[{"time_offset":1500,"content":"腾讯一","content_style":{"color":"#ff0000"}}]})).into_response(),
                        "/qq/segment/qvid123/segment2" => axum::Json(json!({"barrage_list":[{"time_offset":61500,"content":"腾讯二","content_style":"{\"color\":65280}"}]})).into_response(),
                        "/mango/info" => {
                            assert_eq!(query.get("cid").unwrap(),"10");
                            assert_eq!(query.get("vid").unwrap(),"20");
                            axum::Json(json!({"code":200,"data":{"info":{"time":"00:01:01"}}})).into_response()
                        }
                        "/mango/info-long" => axum::Json(json!({"code":200,"data":{"info":{"time":"01:05:00"}}})).into_response(),
                        "/mango/comments" => {
                            let time=query.get("time").unwrap().parse::<u64>().unwrap();
                            axum::Json(json!({"data":{"items":[{"time":time+2500,"content":format!("芒果{time}")}]}})).into_response()
                        }
                        "/youku/info" => axum::Json(json!({"duration":61})).into_response(),
                        "/youku/identity" => ([("set-cookie","cna=fixture-guid; Domain=youku.com; Path=/; Secure")],"identity").into_response(),
                        "/youku/token" => {
                            let mut response="token".into_response();
                            response.headers_mut().append("set-cookie","_m_h5_tk=0123456789abcdef0123456789abcdef_123; Path=/".parse().unwrap());
                            response.headers_mut().append("set-cookie","_m_h5_tk_enc=fixture-enc; Path=/".parse().unwrap());
                            response
                        }
                        "/youku/comments" => axum::Json(json!({"data":{"result":[{"playat":3500,"content":"优酷原生","propertis":"{\"color\":255}"}]}})).into_response(),
                        "/youku/comments-variants" => {
                            let form=url::form_urlencoded::parse(&body).into_owned().collect::<HashMap<_,_>>();
                            let message:Value=serde_json::from_str(&form["data"]).unwrap();
                            let payload=json!({"result":[{"playat":message["mat"].as_u64().unwrap()*60_000+500,"content":"优酷嵌套","propertis":"{}"}]});
                            if message["mat"]==0 {
                                format!("utility123({});",json!({"data":{"result":payload.to_string()}})).into_response()
                            } else {
                                axum::Json(json!({"result":payload.to_string()})).into_response()
                            }
                        }
                        "/youku/redirect" => (StatusCode::FOUND,[("location",format!("{base}/capture?token=must-not-follow"))],"private-response-secret").into_response(),
                        "/360" => {
                            if let Some(platform)=query.get("kw").and_then(|title|title.strip_prefix("三平台")) {
                                let (key,url)=match platform {
                                    "腾讯"=>("qq","https://v.qq.com/x/cover/cid/qvid123.html"),
                                    "芒果"=>("imgo","https://www.mgtv.com/b/10/20.html"),
                                    "优酷"=>("youku","https://v.youku.com/v_show/id_XFixture=.html"),
                                    _=>("qiyi","https://www.iqiyi.com/v_native2.html"),
                                };
                                let title=query.get("kw").unwrap();
                                return axum::Json(json!({"data":{"longData":{"rows":[{"title":title,"playlinks":{key:[{"period_alias":"2","url":url}]}}]}}})).into_response();
                            }
                            if query.get("kw").is_some_and(|title| title.contains("原生第二季")) {
                                return axum::Json(json!({"data":{"longData":{"rows":[
                                    {"title":"原生第三季","playlinks":{"qiyi":[{"period_alias":"2","url":"https://www.iqiyi.com/v_wrong.html"}]}},
                                    {"title":"<em>原生第二季</em>","playlinks":{"qiyi":[{"period_alias":"2","url":"https://www.iqiyi.com/v_native2.html"},{"period_alias":"1","url":"https://www.iqiyi.com/v_native1.html"}]}}
                                ]}}})).into_response();
                            }
                            axum::Json(json!({"data":{"longData":{"rows":[]}}})).into_response()
                        }
                        "/iqiyi/search" => {
                            let title = query.get("key").map(String::as_str).unwrap_or_default();
                            if title == "原生第二季" || title == "全集匹配" {
                                let videos = if title == "全集匹配" { json!([]) } else { json!([{"itemNumber":2,"tvId":"123456","timeLength":601}]) };
                                return axum::Json(json!({"data":{"docinfos":[
                                    {"albumDocInfo":{"channel":"channel,2","albumTitle":"原生第三季","videoinfos":[{"itemNumber":2,"tvId":"999999","timeLength":300}]}},
                                    {"albumDocInfo":{"channel":"channel,2","albumTitle":title,"albumId":"9000","videoinfos":videos}}
                                ]}})).into_response();
                            }
                            axum::Json(json!({"data":{"docinfos":[]}})).into_response()
                        }
                        "/iqiyi/episodes" => {
                            assert_eq!(query.get("aid").unwrap(), "9000");
                            axum::Json(json!({"data":{"epsodelist":[{"order":2,"tvId":"123456","duration":"00:10:01"}]}})).into_response()
                        }
                        path if ["/iqiyi/bullet/","/iqiyi/partial/","/iqiyi/bomb/"].iter().any(|prefix|path.starts_with(prefix)) => {
                            assert!(path.contains("/34/56/123456_"));
                            let segment = path.rsplit('_').next().unwrap().trim_end_matches(".z").parse::<u32>().unwrap();
                            if path.starts_with("/iqiyi/partial/") && segment==1 { return "invalid-zlib".into_response(); }
                            let xml = format!("<barrage><data><entry><list><bulletInfo><content>原生&amp;{segment}</content><showTime>{}.5</showTime><color>ff0000</color></bulletInfo></list></entry></data></barrage>", segment * 100);
                            let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                            if path.starts_with("/iqiyi/bomb/") { encoder.write_all(&vec![b'x';128*1024]).unwrap(); }
                            else {encoder.write_all(xml.as_bytes()).unwrap();}
                            encoder.finish().unwrap().into_response()
                        }
                        "/empty/api/v2/search/anime" => {
                            axum::Json(json!({"animes":[]})).into_response()
                        }
                        "/dandan/api/v2/search/anime" => {
                            let title =
                                query.get("keyword").map(String::as_str).unwrap_or_default();
                            if title.contains("missing") || title.contains("全集") {
                                return axum::Json(json!({"animes":[]})).into_response();
                            }
                            if title.contains("slow") {
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                            axum::Json(json!({"animes":[{"animeId":101,"animeTitle":title}]}))
                                .into_response()
                        }
                        "/dandan/api/v2/bangumi/101" => axum::Json(
                            json!({"bangumi":{"episodes":[{"episodeId":501},{"episodeId":502}]}}),
                        )
                        .into_response(),
                        "/dandan/api/v2/comment/502" => {
                            assert_eq!(query.get("format").unwrap(), "xml");
                            XML.into_response()
                        }
                        _ => (StatusCode::NOT_FOUND, "fixture endpoint not found").into_response(),
                    }
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { base, calls, task }
    }
    fn options(&self) -> SourceDanmakuOptions {
        let url = |path: &str| Url::parse(&format!("{}{path}", self.base)).unwrap();
        SourceDanmakuOptions {
            endpoints: SourceDanmakuEndpoints {
                bilibili: url("/bili"),
                dandan: vec![url("/empty/"), url("/dandan/")],
                search360: url("/360"),
                iqiyi_search: url("/iqiyi/search"),
                iqiyi_episodes: url("/iqiyi/episodes"),
                iqiyi_comments: url("/iqiyi/bullet/"),
                qq_base: url("/qq/base/"),
                qq_segments: url("/qq/segment/"),
                mango_info: url("/mango/info"),
                mango_comments: url("/mango/comments"),
                youku_info: url("/youku/info"),
                youku_identity: url("/youku/identity"),
                youku_token: url("/youku/token"),
                youku_comments: url("/youku/comments"),
            },
            ..SourceDanmakuOptions::default()
        }
    }
    fn service(&self) -> SourceDanmaku {
        SourceDanmaku::with_options(self.options()).unwrap()
    }
    fn bili(&self, id: u32) -> SourceDanmakuRequest {
        SourceDanmakuRequest::Bilibili {
            url: format!("{}/bili?oid={id}", self.base),
        }
    }
    fn recorded(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}
fn automatic(title: &str, index: &str) -> SourceDanmakuRequest {
    SourceDanmakuRequest::Match {
        title: title.into(),
        index: index.into(),
        vod_url: None,
    }
}

#[test]
fn source_danmaku_reads_only_valid_structured_metadata_and_bili_urls() {
    assert!(
        SourceDanmakuRequest::from_spider(&json!({}))
            .unwrap()
            .is_none()
    );
    assert!(
        SourceDanmakuRequest::from_spider(&json!({"danmaku":""}))
            .unwrap()
            .is_none()
    );
    let parsed = SourceDanmakuRequest::from_spider(
        &json!({"sourceDanmaku":{"kind":"match","title":"标题","index":"2","vodUrl":""}}),
    )
    .unwrap()
    .unwrap();
    assert!(
        matches!(parsed, SourceDanmakuRequest::Match{title,index,..} if title == "标题" && index == "2")
    );
    let parsed = SourceDanmakuRequest::from_spider(
        &json!({"danmaku":"https://api.bilibili.com/x/v1/dm/list.so?oid=123"}),
    )
    .unwrap()
    .unwrap();
    assert!(matches!(parsed, SourceDanmakuRequest::Bilibili{url} if url.ends_with("oid=123")));
    for payload in [
        json!({"sourceDanmaku":{}}),
        json!({"sourceDanmaku":{"kind":"other"}}),
        json!({"sourceDanmaku":{"kind":"match","title":4,"index":"2"}}),
        json!({"sourceDanmaku":{"kind":"match","title":"标题"}}),
        json!({"danmaku":123}),
        json!({"sourceDanmaku":false}),
    ] {
        assert!(
            SourceDanmakuRequest::from_spider(&payload).is_err(),
            "{payload}"
        );
    }
}

#[tokio::test]
async fn source_danmaku_loads_native_bili_xml_with_normalized_timeline_items() {
    let f = Fixture::new().await;
    let result = f
        .service()
        .load(f.bili(1), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.comments.len(), 3);
    assert_eq!(
        result.comments[0],
        json!({"time":1.0,"mode":1,"color":"#00FF00","text":"顶部"})
    );
    assert_eq!(result.comments[2]["text"], "滚动&文本");
    assert_eq!(result.provider.as_deref(), Some("bilibili"));
    assert!(!result.cache_hit);
    assert!(!result.coverage.is_empty());
    for call in f.recorded() {
        for key in ["authorization", "cookie", "x-private"] {
            assert!(!call.headers.contains_key(key));
        }
    }
}

#[tokio::test]
async fn source_danmaku_matches_dandan_hosts_in_order_and_uses_episode_ordinal() {
    let f = Fixture::new().await;
    let service = f.service();
    let result = service
        .load(automatic("测 试", "第2集"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.comments.len(), 3);
    assert_eq!(result.provider.as_deref(), Some("dandan"));
    let calls = f.recorded();
    let empty = calls
        .iter()
        .position(|c| c.uri.starts_with("/empty/api/v2/search/anime?"))
        .unwrap();
    let matched = calls
        .iter()
        .position(|c| c.uri.starts_with("/dandan/api/v2/search/anime?"))
        .unwrap();
    assert!(empty < matched);
    assert!(calls.iter().any(|c| c.uri == "/dandan/api/v2/bangumi/101"));
    assert!(
        calls
            .iter()
            .any(|c| c.uri == "/dandan/api/v2/comment/502?format=xml")
    );
    let count = calls.len();
    let cached = service
        .load(automatic("测试", "2"), CancellationToken::new())
        .await
        .unwrap();
    assert!(cached.cache_hit);
    assert_eq!(f.recorded().len(), count);
}

#[tokio::test]
async fn source_danmaku_rejects_untrusted_urls_titles_and_episode_numbers_before_http() {
    let f = Fixture::new().await;
    let service = f.service();
    for request in [
        SourceDanmakuRequest::Bilibili {
            url: "https://outside.invalid/data.xml".into(),
        },
        SourceDanmakuRequest::Bilibili {
            url: format!(
                "http://user:password@{}/bili?oid=1",
                f.base.trim_start_matches("http://")
            ),
        },
        SourceDanmakuRequest::Bilibili {
            url: format!("{}/bili?oid=1&private=secret", f.base),
        },
        automatic("", "2"),
        automatic("标题", "0"),
        automatic("标题", "2001"),
        automatic("标题", "missing"),
        automatic(&"x".repeat(4097), "2"),
    ] {
        assert!(
            service
                .load(request, CancellationToken::new())
                .await
                .is_err()
        );
    }
    assert!(f.recorded().is_empty());
}

#[tokio::test]
async fn source_danmaku_does_not_follow_redirects_or_expose_remote_error_bodies() {
    let f = Fixture::new().await;
    let service = f.service();
    for id in [2, 7] {
        let error = service
            .load(f.bili(id), CancellationToken::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-response-secret"));
        assert!(!error.contains("must-not-follow"));
    }
    assert!(!f.recorded().iter().any(|c| c.uri.starts_with("/capture")));
}

#[tokio::test]
async fn source_danmaku_bounds_response_bytes_requests_and_item_counts() {
    let f = Fixture::new().await;
    let mut options = f.options();
    options.max_bytes = 1024;
    let service = SourceDanmaku::with_options(options).unwrap();
    assert!(
        service
            .load(f.bili(5), CancellationToken::new())
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    let service = f.service();
    assert!(
        service
            .load(f.bili(6), CancellationToken::new())
            .await
            .is_err()
    );
    let mut options = f.options();
    options.max_requests = 1;
    let service = SourceDanmaku::with_options(options).unwrap();
    assert!(
        service
            .load(automatic("missing", "2"), CancellationToken::new())
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
}

#[tokio::test]
async fn source_danmaku_cancel_and_total_timeout_recover_without_caching_failure() {
    let f = Fixture::new().await;
    let mut options = f.options();
    options.timeout = Duration::from_millis(80);
    let service = SourceDanmaku::with_options(options).unwrap();
    let error = service
        .load(f.bili(3), CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("超时"), "{error}");
    let cancel = CancellationToken::new();
    let timer = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        timer.cancel();
    });
    let error = service
        .load(f.bili(3), cancel)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("取消"), "{error}");
    assert!(
        service
            .load(f.bili(1), CancellationToken::new())
            .await
            .is_ok()
    );
    assert_eq!(
        f.recorded()
            .iter()
            .filter(|c| c.uri == "/bili?oid=3")
            .count(),
        2
    );
}

#[tokio::test]
async fn source_danmaku_negative_cache_never_reports_empty_success() {
    let f = Fixture::new().await;
    let service = f.service();
    assert!(
        service
            .load(automatic("missing", "2"), CancellationToken::new())
            .await
            .is_err()
    );
    let count = f.recorded().len();
    assert!(count > 0);
    assert!(
        service
            .load(automatic("missing", "第2集"), CancellationToken::new())
            .await
            .is_err()
    );
    assert_eq!(f.recorded().len(), count);
}

#[tokio::test]
async fn source_danmaku_cache_evicts_after_twelve_results() {
    let f = Fixture::new().await;
    let service = f.service();
    for id in 10..23 {
        service
            .load(f.bili(id), CancellationToken::new())
            .await
            .unwrap();
    }
    assert_eq!(f.recorded().len(), 13);
    let result = service
        .load(f.bili(10), CancellationToken::new())
        .await
        .unwrap();
    assert!(!result.cache_hit);
    assert_eq!(f.recorded().len(), 14);
}

#[tokio::test]
async fn source_danmaku_matches_360_locally_and_decodes_native_iqiyi_segments() {
    let f = Fixture::new().await;
    let result = f
        .service()
        .load(automatic("原生第二季", "2"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.provider.as_deref(), Some("iqiyi"));
    assert_eq!(result.comments.len(), 3);
    assert_eq!(
        result.comments[0],
        json!({"time":100.5,"mode":0,"color":"#FF0000","text":"原生&1"})
    );
    let calls = f.recorded();
    assert!(calls[0].uri.starts_with("/360?"));
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.uri.starts_with("/iqiyi/bullet/"))
            .count(),
        3
    );
    assert!(!calls.iter().any(|c| c.uri.contains("api/v2/")));
    assert!(!calls.iter().any(|c| c.uri.contains("999999")));
}

#[tokio::test]
async fn source_danmaku_iqiyi_album_lookup_selects_exact_episode_and_parses_duration() {
    let f = Fixture::new().await;
    let result = f
        .service()
        .load(automatic("全集匹配", "2"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.provider.as_deref(), Some("iqiyi"));
    assert_eq!(result.comments.len(), 3);
    assert!(
        f.recorded()
            .iter()
            .any(|c| c.uri == "/iqiyi/episodes?aid=9000&size=500&page=1")
    );
}

#[tokio::test]
async fn source_danmaku_validates_match_vod_url_even_when_title_episode_is_cached() {
    let f = Fixture::new().await;
    let service = f.service();
    service
        .load(automatic("缓存验证", "2"), CancellationToken::new())
        .await
        .unwrap();
    let before = f.recorded().len();
    let request = SourceDanmakuRequest::Match {
        title: "缓存验证".into(),
        index: "2".into(),
        vod_url: Some("https://outside.invalid/private?token=fixture".into()),
    };
    assert!(
        service
            .load(request, CancellationToken::new())
            .await
            .is_err()
    );
    assert_eq!(f.recorded().len(), before);
}

fn with_vod_url(title: &str, url: &str) -> SourceDanmakuRequest {
    SourceDanmakuRequest::Match {
        title: title.into(),
        index: "2".into(),
        vod_url: Some(url.into()),
    }
}

#[tokio::test]
async fn source_danmaku_native_platform_tencent_reads_raw_segments_before_matchers() {
    let f = Fixture::new().await;
    let result = f
        .service()
        .load(
            with_vod_url("腾讯直取", "https://v.qq.com/x/cover/cid/qvid123.html"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.provider.as_deref(), Some("tencent"));
    assert_eq!(
        result.comments,
        json!([
            {"time":1.5,"mode":0,"color":"#FF0000","text":"腾讯一"},
            {"time":61.5,"mode":0,"color":"#00FF00","text":"腾讯二"}
        ])
        .as_array()
        .unwrap()
        .clone()
    );
    assert_eq!(f.recorded().len(), 3);
    assert!(
        f.recorded()
            .iter()
            .all(|call| call.uri.starts_with("/qq/") && !call.headers.contains_key("cookie"))
    );
}

#[tokio::test]
async fn source_danmaku_native_platform_mango_reads_minute_segments() {
    let f = Fixture::new().await;
    let result = f
        .service()
        .load(
            with_vod_url("芒果直取", "https://www.mgtv.com/b/10/20.html"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.provider.as_deref(), Some("mango"));
    assert_eq!(result.comments.len(), 2);
    assert_eq!(result.comments[0]["time"], 2.5);
    assert_eq!(result.comments[1]["time"], 62.5);
    let calls = f.recorded();
    assert_eq!(calls.len(), 3);
    assert!(
        calls
            .iter()
            .any(|call| call.uri == "/mango/comments?vid=20&cid=10&time=60000")
    );
    assert!(
        calls
            .iter()
            .all(|call| !call.headers.contains_key("cookie"))
    );
}

#[tokio::test]
async fn source_danmaku_native_platform_youku_signs_raw_requests_and_isolates_cookies() {
    let f = Fixture::new().await;
    let result = f
        .service()
        .load(
            with_vod_url("优酷直取", "https://v.youku.com/v_show/id_XFixture=.html"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        result.provider.as_deref(),
        Some("youku"),
        "{:?}; {:?}",
        result.diagnostics,
        f.recorded()
            .iter()
            .map(|call| call.uri.split('?').next().unwrap_or_default())
            .collect::<Vec<_>>()
    );
    assert_eq!(result.comments.len(), 2);
    assert_eq!(
        result.comments[0],
        json!({"time":3.5,"mode":0,"color":"#0000FF","text":"优酷原生"})
    );
    let calls = f.recorded();
    assert_eq!(calls.len(), 5);
    for call in &calls {
        if !call.uri.starts_with("/youku/comments?") {
            assert!(!call.headers.contains_key("cookie"));
            continue;
        }
        assert_eq!(call.method, Method::POST);
        assert_eq!(
            call.headers["cookie"],
            "_m_h5_tk=0123456789abcdef0123456789abcdef_123;_m_h5_tk_enc=fixture-enc;"
        );
        let form = url::form_urlencoded::parse(&call.body)
            .into_owned()
            .collect::<HashMap<_, _>>();
        let data = form.get("data").unwrap();
        let message: Value = serde_json::from_str(data).unwrap();
        let encoded = message["msg"].as_str().unwrap();
        assert_eq!(
            message["sign"],
            format!(
                "{:x}",
                md5::compute(format!("{encoded}MkmC9SoIw6xCkSKHhJ7b5D2r51kBiREr"))
            )
        );
        let raw: Value = serde_json::from_slice(&STANDARD.decode(encoded).unwrap()).unwrap();
        assert_eq!(raw["guid"], "fixture-guid");
        assert_eq!(raw["vid"], "XFixture=");
        assert_eq!(raw["ctime"], message["ctime"]);
        assert!(raw["mat"].as_u64().unwrap() < 2);
        assert!(raw.get("sign").is_none());
        let url = Url::parse(&format!("{}{uri}", f.base, uri = call.uri)).unwrap();
        let query = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
        let timestamp = query.get("t").unwrap();
        assert_eq!(
            query["sign"],
            format!(
                "{:x}",
                md5::compute(format!(
                    "0123456789abcdef0123456789abcdef&{timestamp}&24679788&{data}"
                ))
            )
        );
    }
}

#[tokio::test]
async fn source_danmaku_native_platform_360_dispatches_all_three_providers() {
    for (title, provider) in [
        ("三平台腾讯", "tencent"),
        ("三平台芒果", "mango"),
        ("三平台优酷", "youku"),
    ] {
        let f = Fixture::new().await;
        let result = f
            .service()
            .load(automatic(title, "2"), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result.provider.as_deref(), Some(provider), "{title}");
        assert!(!f.recorded().iter().any(|call| call.uri.contains("api/v2/")));
    }
}

#[tokio::test]
async fn source_danmaku_date_index_uses_exact_weekly_anchor_and_cache_identity() {
    let f = Fixture::new().await;
    let service = f.service();
    let result = service
        .load(
            automatic("日期索引", "2023-08-06期"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.provider.as_deref(), Some("dandan"));
    let before = f.recorded().len();
    let cached = service
        .load(automatic("日期索引", "S03EP02"), CancellationToken::new())
        .await
        .unwrap();
    assert!(cached.cache_hit);
    assert_eq!(before, f.recorded().len());
}

#[tokio::test]
async fn source_danmaku_repairs_only_match_timelines_with_multiple_near_zero_times() {
    let f = Fixture::new().await;
    let service = f.service();
    let result = service
        .load(
            with_vod_url("零时间修复", &format!("{}/bili?oid=8", f.base)),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        result
            .comments
            .iter()
            .map(|item| item["time"].as_f64().unwrap())
            .collect::<Vec<_>>(),
        vec![0.0, 2400.0, 4800.0]
    );
    assert_eq!(
        result
            .comments
            .iter()
            .map(|item| item["text"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["零一", "零二", "零三"]
    );
    assert_eq!(result.comments[1]["mode"], 1);
    assert_eq!(result.comments[2]["color"], "#000003");
    let direct = service
        .load(f.bili(8), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        direct
            .comments
            .iter()
            .map(|item| item["time"].as_f64().unwrap())
            .collect::<Vec<_>>(),
        vec![0.0, 0.02, 0.04]
    );
    for (id, title, times) in [
        (9, "单条时间", vec![0.0]),
        (24, "混合时间", vec![0.0, 0.051]),
    ] {
        let result = service
            .load(
                with_vod_url(title, &format!("{}/bili?oid={id}", f.base)),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            result
                .comments
                .iter()
                .map(|item| item["time"].as_f64().unwrap())
                .collect::<Vec<_>>(),
            times
        );
    }
}

#[tokio::test]
async fn source_danmaku_youku_decodes_jsonp_and_bounded_nested_result_strings() {
    let f = Fixture::new().await;
    let mut options = f.options();
    options.endpoints.youku_comments =
        Url::parse(&format!("{}/youku/comments-variants", f.base)).unwrap();
    let service = SourceDanmaku::with_options(options).unwrap();
    let result = service
        .load(
            with_vod_url("优酷JSONP", "https://v.youku.com/v_show/id_XFixture=.html"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.provider.as_deref(), Some("youku"));
    assert_eq!(result.comments.len(), 2);
    assert_eq!(result.comments[1]["time"], 60.5);
}

#[tokio::test]
async fn source_danmaku_rejects_malicious_segment_indexes_and_enforces_direct_request_budget() {
    for id in ["traversal", "oversized", "qvid123"] {
        let f = Fixture::new().await;
        let mut options = f.options();
        options.endpoints.dandan.clear();
        if id == "qvid123" {
            options.max_requests = 1;
        }
        let service = SourceDanmaku::with_options(options).unwrap();
        assert!(
            service
                .load(
                    with_vod_url(
                        "恶意分段",
                        &format!("https://v.qq.com/x/cover/cid/{id}.html")
                    ),
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
        assert!(
            f.recorded()
                .iter()
                .all(|call| !call.uri.starts_with("/qq/segment/")
                    && !call.uri.starts_with("/capture"))
        );
    }
}

#[tokio::test]
async fn source_danmaku_youku_never_forwards_anonymous_cookies_after_redirect_or_to_other_origins()
{
    let f = Fixture::new().await;
    let mut options = f.options();
    options.endpoints.youku_comments = Url::parse("https://outside.invalid/comments").unwrap();
    assert!(SourceDanmaku::with_options(options).is_err());
    assert!(f.recorded().is_empty());
    let mut options = f.options();
    options.endpoints.dandan.clear();
    options.endpoints.youku_comments = Url::parse(&format!("{}/youku/redirect", f.base)).unwrap();
    let service = SourceDanmaku::with_options(options).unwrap();
    let error = service
        .load(
            with_vod_url("优酷重定向", "https://v.youku.com/v_show/id_XFixture=.html"),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    for secret in [
        "0123456789abcdef",
        "fixture-enc",
        "private-response-secret",
        "must-not-follow",
    ] {
        assert!(!error.contains(secret));
    }
    let calls = f.recorded();
    assert!(!calls.iter().any(|call| call.uri.starts_with("/capture")));
    assert!(
        calls
            .iter()
            .filter(|call| !call.uri.starts_with("/youku/redirect"))
            .all(|call| !call.headers.contains_key("cookie"))
    );
}

#[tokio::test]
async fn source_danmaku_iqiyi_reports_partial_segments_and_counts_decompressed_bytes() {
    let f = Fixture::new().await;
    let mut options = f.options();
    options.endpoints.iqiyi_comments = Url::parse(&format!("{}/iqiyi/partial/", f.base)).unwrap();
    let result = SourceDanmaku::with_options(options)
        .unwrap()
        .load(automatic("原生第二季", "2"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.comments.len(), 2);
    assert!(
        result
            .diagnostics
            .iter()
            .any(|message| message.contains("1 个原生弹幕分段"))
    );
    let mut options = f.options();
    options.max_bytes = 4096;
    options.endpoints.iqiyi_comments = Url::parse(&format!("{}/iqiyi/bomb/", f.base)).unwrap();
    let error = SourceDanmaku::with_options(options)
        .unwrap()
        .load(automatic("原生第二季", "2"), CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("预算"), "{error}");
}

#[tokio::test]
async fn source_danmaku_default_budget_can_cover_long_form_native_minute_segments() {
    let f = Fixture::new().await;
    let mut options = f.options();
    options.endpoints.mango_info = Url::parse(&format!("{}/mango/info-long", f.base)).unwrap();
    let service = SourceDanmaku::with_options(options).unwrap();
    let result = service
        .load(
            with_vod_url("长片弹幕", "https://www.mgtv.com/b/10/20.html"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.provider.as_deref(), Some("mango"));
    assert_eq!(result.comments.len(), 65);
    assert_eq!(f.recorded().len(), 66);
}
