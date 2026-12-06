use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use crayon_core::{
    catalogue::Catalogue,
    http::Net,
    media::Media,
    sources::Sources,
    spider::{Spider, native_manifest},
    storage::Store,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const MEDIA: &str = "https://media.invalid/master.m3u8?sig=a%2Fb+raw&x=1";
const FTP: &str = "ftp://p2p.invalid/hash/影片.mkv?key=a%2Fb+raw";
const FRAGMENT: &str = "https://media.invalid/a$raw.mp4?sig=x#fragment";
const UA: &str = "Mozilla/5.0 (Linux; Android 11; Redmi K30 Pro Zoom Edition Build/RKQ1.200826.002; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/90.0.4430.210 Mobile Safari/537.36;webank/h5face;webank/1.0;netType:NETWORK_WIFI;appVersion:416;packageName:com.jp3.xg3";

#[derive(Clone)]
struct Call {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: Vec<u8>,
}
impl Call {
    fn query(&self) -> HashMap<String, String> {
        url::Url::parse(&format!("http://fixture.invalid{}", self.uri))
            .unwrap()
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }
    fn path(&self) -> &str {
        self.uri.split('?').next().unwrap()
    }
    fn assert_headers(&self) {
        assert_eq!(self.method, Method::GET);
        assert_eq!(self.headers["user-agent"], UA);
        assert_eq!(self.headers["accept"], "application/json, text/plain, */*");
        assert_eq!(self.headers["x-requested-with"], "com.jp3.xg3");
        for key in ["authorization", "cookie", "x-private", "origin", "referer"] {
            assert!(!self.headers.contains_key(key));
        }
    }
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    spider: Arc<Spider>,
    store: Arc<Store>,
    stopped: Arc<AtomicUsize>,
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
        let stopped = Arc::new(AtomicUsize::new(0));
        let app=Router::new().fallback(any({
            let calls=calls.clone(); let base=base.clone(); let stopped=stopped.clone();
            move |method:Method,uri:Uri,headers:HeaderMap,body:Bytes| {
                let calls=calls.clone(); let base=base.clone(); let stopped=stopped.clone();
                async move {
                    calls.lock().unwrap().push(Call{method:method.clone(),uri:uri.to_string(),headers:headers.clone(),body:body.to_vec()});
                    let path=uri.path();
                    if path.ends_with("/select") {
                        let key=decode_query(&body);
                        if key.contains("slow-query") { tokio::time::sleep(Duration::from_secs(3)).await; }
                        let mode=if key.contains("slow-body") {"slow"} else {"file"};
                        let size=if mode=="slow" {128*1024*1024} else if key.contains("size-mismatch") {4097} else {4096};
                        let url=if key.contains("p2p-only") {"ftp://peer.invalid/not-http".to_owned()} else {format!("{base}/mirror/{mode}")};
                        let mut bytes=if key.contains("not-found") {p2s_packet(&2_u32.to_be_bytes())} else if key.contains("p2p-valid")||key.contains("p2p-http") {p2s_peer_response(key.contains("p2p-http").then_some(url.as_str()),&format!("{base}/mirror-ref/"),size)} else {p2s_response(&url,&format!("{base}/mirror-ref/"),size,!key.contains("no-mirror"))};
                        if key.contains("bad-crc") { *bytes.last_mut().unwrap()^=1; }
                        if key.contains("bad-framing") { bytes.pop(); }
                        return ([("content-type","application/octet-stream")],bytes).into_response();
                    }
                    if path=="/mirror/slow" {
                        let guard=StreamStopped(stopped);
                        let body=Body::from_stream(stream::unfold((guard,0_u32),|(guard,index)|async move {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            Some((Ok::<_,std::io::Error>(Bytes::from(vec![index as u8;64*1024])),(guard,index+1)))
                        }));
                        return axum::response::Response::builder().header("content-type","video/mp4").header("content-length",128*1024*1024).body(body).unwrap();
                    }
                    if path=="/mirror/file" {
                        let bytes=media_bytes();
                        let range=headers.get("range").map(|value| {
                            let (start,end)=value.to_str().unwrap().strip_prefix("bytes=").unwrap().split_once('-').unwrap();
                            (start.parse::<usize>().unwrap(),end.parse::<usize>().unwrap())
                        });
                        let (status,start,end)=range.map(|(start,end)|(StatusCode::PARTIAL_CONTENT,start,end)).unwrap_or((StatusCode::OK,0,bytes.len()-1));
                        let mut response=axum::response::Response::builder().status(status).header("content-type","video/mp4").header("accept-ranges","bytes").header("content-length",end-start+1);
                        if range.is_some() { response=response.header("content-range",format!("bytes {start}-{end}/{}",bytes.len())); }
                        return response.body(if method==Method::HEAD {Body::empty()} else {Body::from(bytes[start..=end].to_vec())}).unwrap();
                    }
                    let query:HashMap<_,_>=url::Url::parse(&format!("http://fixture.invalid{uri}")).unwrap().query_pairs().map(|(k,v)|(k.into_owned(),v.into_owned())).collect();
                    if path.ends_with("/dns") {
                        let data=if path.contains("/no_domain/") {"\"\"".to_owned()} else if path.contains("/many_domains/") {std::iter::repeat_n("https://unused.invalid",33).collect::<Vec<_>>().join(",")} else {format!("\"{base}/discover/reject/, {base}/discover/chosen///\"")};
                        return axum::Json(json!({"Answer":[{"data":data},{"data":"https://must-not-use.invalid"}]})).into_response();
                    }
                    if path.ends_with("/settings/resourceDomainConfig") {
                        if path.contains("/initial/")||path.contains("/reject/") {return axum::Json(json!({"data":{}})).into_response();}
                        if path.contains("/package/")||path.contains("/empty_config/") {return axum::Json(json!({"imgDomain":"","data":null})).into_response();}
                        if path.contains("/chosen/") {return axum::Json(json!({"data":{"imgDomain":""}})).into_response();}
                        return axum::Json(json!({"data":{"imgDomain":format!("{base}/image-first/, , {base}/image-last///,")}})).into_response();
                    }
                    if path.ends_with("/settings/packageDomainConfig") {
                        let data=if path.contains("/empty_config/") {Value::Null} else {json!({"imgDomain":format!("{base}/package-images///")})};
                        return axum::Json(json!({"data":data})).into_response();
                    }
                    if path.ends_with("/home_fenlei") {
                        if path.contains("/slow/")||path.contains("/slow_destroy/") {tokio::time::sleep(Duration::from_secs(3)).await;}
                        if path.contains("/bad_json/") {return "private-upstream-body".into_response();}
                        if path.contains("/http_error/") {return (StatusCode::FORBIDDEN,"private-upstream-body").into_response();}
                        if path.contains("/huge/") {return "x".repeat(8*1024*1024+1).into_response();}
                        if path.contains("/redirect/") {return (StatusCode::FOUND,[("location",format!("{}/private",base.replace("127.0.0.1","localhost")))]).into_response();}
                        let rows=json!([{"id":88,"name":"推荐"},{"id":"1","name":"电影"},{"id":"67","name":"短剧"},{"id":"2","name":"剧集"},{"id":"3","name":"动漫"},{"id":"4","name":"综艺"},{"id":"5","name":"纪录"},{"id":"6","name":"第七分类"}]);
                        return axum::Json(if path.contains("/raw_classes/"){rows}else{json!({"data":rows})}).into_response();
                    }
                    if path.ends_with("/filterOptions") {
                        return axum::Json(json!({"data":[
                            {"key":"sort","data":[{"name":"更新","id":"update"},{"name":"评分","id":"score"}]},
                            {"key":"area","data":[{"name":"全部","id":""},{"name":"中国大陆","id":"大陆"}]},
                            {"key":"year","data":[{"name":"全部年份","id":""},{"name":"2026年","id":2026},{"name":"2024","id":2024}]},
                            {"key":"category_id","data":[{"name":"爱情","id":9}]},
                            {"key":"custom","data":[{"name":"自定义","id":"raw"}]},{"key":"empty","data":[]}
                        ]})).into_response();
                    }
                    let card=json!({"id":"id &?+","title":"原始作品 +😀","path":"/covers/path.jpg","cover_image":"ignored.jpg","thumbnail":"ignored2.jpg","mask":"更新至12集","score":9.6});
                    if path.ends_with("/slide/list") {
                        let mut cover=card.clone(); cover["id"]=json!("id$$$retained"); cover["title"]=json!("标题$$$保持"); cover["path"]=json!(""); cover["cover_image"]=json!("//cover.invalid/cover.jpg"); cover["mask"]=json!("");
                        let mut thumb=card.clone(); thumb["path"]=json!("");thumb["cover_image"]=json!("");thumb["thumbnail"]=json!("ftp://images.invalid/thumbnail.jpg");
                        let mut relative=card.clone(); relative["path"]=json!("relative.jpg");
                        let mut rows=vec![card,cover,thumb,relative];
                        if path.contains("/too_many/") {rows=vec![json!({"id":1});20_001];}
                        if path.contains("/large_field/") {rows[0]["title"]=json!("x".repeat(8193));}
                        if path.contains("/bad_card/") {rows=vec![Value::Null];}
                        return axum::Json(json!({"data":rows})).into_response();
                    }
                    if path.ends_with("/crumb/list")||path.ends_with("/crumb/shortList") {
                        let count=if query.get("page").is_some_and(|p|p=="003"){15}else{1};
                        return axum::Json(json!({"data":vec![card;count],"total":999})).into_response();
                    }
                    if path.ends_with("/search/videoV2") {return axum::Json(json!({"data":[card]})).into_response();}
                    if path.ends_with("/api/detail") {
                        return axum::Json(json!({"data":{"description":"短剧简介","year":"ignored","playlist":[null,{"title":"空","url":""},{"title":"第8集","url":FTP},{"title":"末集","url":MEDIA}]}})).into_response();
                    }
                    if path.ends_with("/video/detailv2") {
                        let primary=if path.contains("/lru/") {
                            let first=query.get("id").is_some_and(|id|id=="first");
                            json!([{"name":"缓存线","source_list":(0..if first {6000}else{1}).map(|i|json!({"source_name":i.to_string(),"url":format!("https://media.invalid/{}.mp4",if first {i.to_string()}else{"new".to_owned()})})).collect::<Vec<_>>()}])
                        } else if path.contains("/many_episodes/") {
                            json!([{"name":"甲","source_list":vec![json!({"source_name":"集","url":MEDIA});10_001]},{"name":"乙","source_list":vec![json!({"source_name":"集","url":MEDIA});10_000]}])
                        } else if path.contains("/vip/") {json!([])} else if path.contains("/no_primary_lines/") {json!([{"name":"空线","source_list":[]}])} else {json!([
                            {"name":"主线","source_list":[{"source_name":"第12集","url":FTP},{"source_name":"第2集","url":MEDIA},null,{"source_name":"空","url":""}]},
                            null,{"name":"空线","source_list":[]},
                            {"name":"次线","source_list":[{"source_name":"重复片段","url":MEDIA},{"source_name":"第#3$集","url":FRAGMENT},{"source_name":"自有协议","url":"xg://opaque:unchanged"}]}
                        ])};
                        return axum::Json(json!({"data":{"description":"<p>详情简介</p>","title":"不得覆盖标识中的片名","year":2026,"area":"中国大陆","actors":[{"name":"演员甲"},{"name":"演员乙"}],"source_list_source":primary,"vip_source_list_source":[{"name":"VIP备用","source_list":[{"source_name":"备用1","url":MEDIA}]}]}})).into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        let spider = Arc::new(Spider::new(store.clone(), Net::new().unwrap()));
        Self {
            base,
            calls,
            spider,
            store,
            stopped,
            task,
            _folder: folder,
        }
    }
    fn site(&self, mode: &str) -> Value {
        let suffix = if matches!(mode, "discover" | "no_domain" | "many_domains") {
            "/initial"
        } else {
            ""
        };
        json!({"key":format!("jianpian-{mode}"),"spiderClass":"com.github.catvod.spider.Jianpian","jar":"must-not-download.jar","ext":"https://ext.invalid","native":{"baseUrl":format!("{}/{mode}{suffix}/",self.base),"discoveryUrl":format!("{}/{mode}/dns",self.base),"p2sBaseUrl":format!("{}/{mode}/",self.base)},"header":{"Authorization":"fixture-private","Cookie":"fixture-private","X-Private":"fixture-private","User-Agent":"wrong","Accept":"wrong","X-Requested-With":"wrong","Origin":"https://attacker.invalid","Referer":"https://attacker.invalid"}})
    }
    async fn call(&self, mode: &str, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(
                &self.site(mode),
                method,
                params,
                5.0,
                &CancellationToken::new(),
            )
            .await
    }
    fn last(&self) -> Call {
        self.calls.lock().unwrap().last().unwrap().clone()
    }
    fn media(&self, mode: &str) -> (Arc<Media>, String, Value) {
        self.media_for_class(mode, "Jianpian")
    }
    fn media_for_class(&self, mode: &str, class: &str) -> (Arc<Media>, String, Value) {
        let mut site = self.site(mode);
        site.as_object_mut().unwrap().remove("spiderClass");
        site["api"] = json!(format!("csp_{class}"));
        self.store.write("sources",&json!([{"id":"s","enabled":true,"url":"https://source.invalid/config","raw":{"sites":[site]}}])).unwrap();
        let sources = Arc::new(Sources::new(self.store.clone()).unwrap());
        let site = sources.sites().unwrap().remove(0);
        assert_eq!(
            site["spiderClass"],
            format!("com.github.catvod.spider.{class}")
        );
        let key = site["key"].as_str().unwrap().to_owned();
        let mut catalogue = Catalogue::new(sources);
        catalogue.spider = self.spider.clone();
        (
            Arc::new(Media::new(Arc::new(catalogue)).unwrap()),
            key,
            site,
        )
    }
}
struct StreamStopped(Arc<AtomicUsize>);
impl Drop for StreamStopped {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
fn media_bytes() -> Vec<u8> {
    let mut bytes = (0..4096)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    bytes[..12].copy_from_slice(b"\0\0\0\x18ftypisom");
    bytes
}
fn p2s_crc(bytes: &[u8]) -> u32 {
    let order = [8, 3, 2, 0, 1, 6, 4, 5, 9, 7];
    let mut input = (0..(bytes.len() / 10).min(10))
        .map(|i| bytes[10 * i + order[i]])
        .collect::<Vec<_>>();
    input.extend_from_slice(bytes);
    let mut crc = 0xffff_ffff_u32;
    for byte in input {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320_u32 & 0_u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}
fn p2s_packet(body: &[u8]) -> Vec<u8> {
    let crc = p2s_crc(body);
    let mut out = vec![0_u8; 44];
    out[..4].copy_from_slice(&0x4834_2316_u32.to_le_bytes());
    out[8..12].copy_from_slice(&(body.len() as u32).to_be_bytes());
    out[12..16].copy_from_slice(&crc.to_be_bytes());
    out.extend(
        body.iter()
            .enumerate()
            .map(|(index, byte)| byte ^ (((crc % 331) + 1) as u8).wrapping_add(index as u8)),
    );
    out
}
fn decode_query(bytes: &[u8]) -> String {
    assert!(bytes.len() >= 59);
    assert_eq!(&bytes[..8], &[0x16, 0x23, 0x34, 0x48, 0, 0, 0, 0]);
    assert!(bytes[16..44].iter().all(|byte| *byte == 0));
    assert_eq!(
        u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize,
        bytes.len() - 44
    );
    let crc = u32::from_be_bytes(bytes[12..16].try_into().unwrap());
    let plain = bytes[44..]
        .iter()
        .enumerate()
        .map(|(index, byte)| byte ^ (((crc % 331) + 1) as u8).wrapping_add(index as u8))
        .collect::<Vec<_>>();
    assert_eq!(p2s_crc(&plain), crc);
    assert_eq!(&plain[..2], &[1, 0]);
    let length = u32::from_le_bytes(plain[2..6].try_into().unwrap()) as usize;
    assert_eq!(plain.len(), length + 15);
    assert!(plain[6 + length..].iter().all(|byte| *byte == 0));
    String::from_utf8(plain[6..6 + length].to_vec()).unwrap()
}
fn p2s_map(entries: &[(u8, u8, Vec<u8>)]) -> Vec<u8> {
    let mut out = (entries.len() as u32).to_be_bytes().to_vec();
    for (name, kind, bytes) in entries {
        out.extend_from_slice(&[*name, b':', *kind]);
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    }
    for (_, _, bytes) in entries {
        out.extend_from_slice(bytes);
    }
    out
}
fn p2s_text(raw: &str) -> Vec<u8> {
    let mut out = (raw.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(raw.as_bytes());
    out
}
fn p2s_response(url: &str, referer: &str, size: u64, has_mirror: bool) -> Vec<u8> {
    let mut mirrors = u32::from(has_mirror).to_be_bytes().to_vec();
    if has_mirror {
        let mirror = p2s_map(&[(b'I', 2, p2s_text(url)), (b'R', 2, p2s_text(referer))]);
        mirrors.extend_from_slice(&(mirror.len() as u32).to_be_bytes());
        mirrors.extend(mirror);
    }
    let mut body = 1_u32.to_be_bytes().to_vec();
    body.extend(p2s_map(&[
        (b'C', 8, mirrors),
        (b'F', 2, {
            let mut hash = 16_u32.to_le_bytes().to_vec();
            hash.extend(0_u8..16);
            hash
        }),
        (b'Z', 2, size.to_le_bytes().to_vec()),
    ]));
    p2s_packet(&body)
}
fn p2s_peer_response(url: Option<&str>, referer: &str, size: u64) -> Vec<u8> {
    let mut mirrors = u32::from(url.is_some()).to_be_bytes().to_vec();
    if let Some(url) = url {
        let mirror = p2s_map(&[(b'I', 2, p2s_text(url)), (b'R', 2, p2s_text(referer))]);
        mirrors.extend_from_slice(&(mirror.len() as u32).to_be_bytes());
        mirrors.extend(mirror);
    }
    let all_hash = md5::compute(media_bytes()).0;
    let file_hash = md5::compute(all_hash).0;
    let binary = |bytes: &[u8]| {
        let mut out = (bytes.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(bytes);
        out
    };
    let mut body = 1_u32.to_be_bytes().to_vec();
    body.extend(p2s_map(&[
        (b'C', 8, mirrors),
        (b'F', 2, binary(&file_hash)),
        (b'H', 2, binary(&all_hash)),
        (b'Z', 2, size.to_le_bytes().to_vec()),
    ]));
    p2s_packet(&body)
}
fn detail_id(id: &str, title: &str, picture: &str, category: &str) -> String {
    format!(
        "jianpian:{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&[id, title, picture, category]).unwrap())
    )
}
fn decoded_id(id: &Value) -> [String; 4] {
    serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(id.as_str().unwrap().strip_prefix("jianpian:").unwrap())
            .unwrap(),
    )
    .unwrap()
}
fn episode_ids(detail: &Value) -> Vec<Vec<String>> {
    detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .map(|line| {
            line.split('#')
                .map(|ep| ep.split_once('$').unwrap().1.to_owned())
                .collect()
        })
        .collect()
}

#[test]
fn jianpian_manifest_matches_exact_installed_class() {
    let site = json!({"spiderClass":"com.github.catvod.spider.Jianpian"});
    let manifest = native_manifest(&site).expect("exact Jianpian class must be registered");
    assert_eq!(manifest["id"], "jianpian");
    assert_eq!(manifest["protocol"], "jianpian-v2-crumb-xg-v1");
    assert_eq!(manifest["fixture"], "spider-jianpian-contract-v1");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["limits"]["pendingTransports"],
        json!([
            "UDP",
            "NAT traversal",
            "compressed peer lists",
            "long-session keepalive"
        ])
    );
    assert_eq!(
        manifest["transportRequirements"],
        json!(["ftp", "tvbox-xg"])
    );
    assert_eq!(
        manifest["capabilities"],
        json!([
            "init", "home", "category", "search", "detail", "player", "destroy"
        ])
    );
    assert!(
        native_manifest(&json!({"spiderClass":"com.github.catvod.spider.JianpianFake"})).is_none()
    );
}

#[tokio::test]
async fn jianpian_lifecycle_and_player_resolve_xg_to_opaque_http_mirror_contexts() {
    let f = Fixture::new().await;
    assert_eq!(
        f.call("good", "init", json!({})).await.unwrap()["initialized"],
        true
    );
    assert!(f.call("good", "homeVideo", json!({})).await.is_err());
    let direct = f.call("good", "player", json!({"id":MEDIA})).await.unwrap();
    assert_eq!(direct, json!({"parse":0,"playUrl":"","url":MEDIA}));
    for address in [FTP, "tvbox-xg:ftp://opaque-p2p-original", "xg://opaque"] {
        let playback = f
            .call("good", "player", json!({"id":address}))
            .await
            .unwrap();
        assert_eq!(playback["parse"], 0);
        assert_eq!(playback["url"], "");
        assert_eq!(playback["jianpianMedia"]["kind"], "xg");
        assert!(uuid::Uuid::parse_str(playback["jianpianMedia"]["id"].as_str().unwrap()).is_ok());
        assert_eq!(
            decode_query(&f.last().body),
            address.strip_prefix("tvbox-xg:").unwrap_or(address)
        );
    }
    assert_eq!(f.calls.lock().unwrap().len(), 3);
    assert_eq!(
        f.call("good", "destroy", json!({})).await.unwrap()["destroyed"],
        true
    );
    assert_eq!(
        f.call("good", "destroy", json!({})).await.unwrap()["destroyed"],
        false
    );
}

#[tokio::test]
async fn jianpian_home_keeps_dynamic_classes_six_filter_sets_and_image_precedence() {
    let f = Fixture::new().await;
    let home = f
        .call("good", "home", json!({"filter":true}))
        .await
        .unwrap();
    assert_eq!(home["class"].as_array().unwrap().len(), 7);
    assert_eq!(home["class"][0], json!({"type_id":"1","type_name":"电影"}));
    assert_eq!(home["class"][6]["type_id"], "6");
    assert_eq!(home["filters"].as_object().unwrap().len(), 6);
    assert!(home["filters"].get("6").is_none());
    assert_eq!(
        home["filters"]["1"],
        json!([
            {"key":"by","name":"排序","value":[{"n":"更新","v":"update"},{"n":"评分","v":"score"}]},
            {"key":"area","name":"地区","value":[{"n":"全部","v":""},{"n":"中国大陆","v":"大陆"}]},
            {"key":"year","name":"年份","value":[{"n":"全部年份","v":""},{"n":"2027","v":"2027"},{"n":"2026年","v":"2026"},{"n":"2024","v":"2024"}]},
            {"key":"category_id","name":"类型","value":[{"n":"爱情","v":"9"}]},
            {"key":"custom","name":"custom","value":[{"n":"自定义","v":"raw"}]}
        ])
    );
    let cards = home["list"].as_array().unwrap();
    assert_eq!(
        cards[0]["vod_pic"],
        format!("{}/image-last/covers/path.jpg", f.base)
    );
    assert_eq!(cards[0]["vod_remarks"], "更新至12集");
    assert_eq!(
        decoded_id(&cards[0]["vod_id"]),
        [
            "id &?+".to_owned(),
            "原始作品 +😀".to_owned(),
            format!("{}/image-last/covers/path.jpg", f.base),
            "0".to_owned()
        ]
    );
    assert_eq!(cards[1]["vod_pic"], "https://cover.invalid/cover.jpg");
    assert_eq!(cards[1]["vod_remarks"], "9.6");
    assert_eq!(decoded_id(&cards[1]["vod_id"])[0], "id$$$retained");
    assert_eq!(decoded_id(&cards[1]["vod_id"])[1], "标题$$$保持");
    assert_eq!(cards[2]["vod_pic"], "ftp://images.invalid/thumbnail.jpg");
    assert_eq!(
        cards[3]["vod_pic"],
        format!("{}/image-last/relative.jpg", f.base)
    );
    assert_eq!(home["parse"], 0);
    assert_eq!(home["jx"], 0);
    let calls = f.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 10);
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path().ends_with("/resourceDomainConfig"))
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path().ends_with("/filterOptions"))
            .map(|c| c.query()["fcate_pid"].clone())
            .collect::<Vec<_>>(),
        ["1", "67", "2", "3", "4", "5"]
    );
    for call in calls {
        call.assert_headers();
    }
    let again = f
        .call("good", "home", json!({"filter":false}))
        .await
        .unwrap();
    assert_eq!(again["filters"], json!({}));
    assert_eq!(f.calls.lock().unwrap().len(), 12);
}

#[tokio::test]
async fn jianpian_discovery_probes_first_txt_answer_in_order_and_package_falls_back() {
    let f = Fixture::new().await;
    let home = f.call("discover", "home", json!({})).await.unwrap();
    assert_eq!(
        home["list"][0]["vod_pic"],
        format!("{}/discover/chosen/covers/path.jpg", f.base)
    );
    let calls = f.calls.lock().unwrap().clone();
    assert_eq!(
        calls.iter().map(Call::path).collect::<Vec<_>>(),
        [
            "/discover/initial/api/v2/settings/resourceDomainConfig",
            "/discover/dns",
            "/discover/reject/api/v2/settings/resourceDomainConfig",
            "/discover/chosen/api/v2/settings/resourceDomainConfig",
            "/discover/chosen/api/v2/settings/resourceDomainConfig",
            "/discover/chosen/api/term/home_fenlei",
            "/discover/chosen/api/slide/list"
        ]
    );
    for call in &calls {
        if call.path().ends_with("/dns") {
            for key in ["authorization", "cookie", "x-private", "x-requested-with"] {
                assert!(!call.headers.contains_key(key));
            }
        } else {
            call.assert_headers();
        }
    }
    let package = f.call("package", "home", json!({})).await.unwrap();
    assert_eq!(
        package["list"][0]["vod_pic"],
        format!("{}/package-images/covers/path.jpg", f.base)
    );
    assert!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.path() == "/package/api/v2/settings/packageDomainConfig")
    );
    let empty = f.call("empty_config", "home", json!({})).await.unwrap();
    assert_eq!(
        empty["list"][0]["vod_pic"],
        format!("{}/empty_config/covers/path.jpg", f.base)
    );
    assert!(f.call("no_domain", "home", json!({})).await.is_err());
    assert!(f.call("many_domains", "home", json!({})).await.is_err());
}

#[tokio::test]
async fn jianpian_ext_normalization_and_raw_category_array_are_supported() {
    let f = Fixture::new().await;
    let mut site = f.site("ext");
    site["native"].as_object_mut().unwrap().remove("baseUrl");
    site["ext"] = json!(format!("  {}/ext-root///  ", f.base));
    let home = f
        .spider
        .call(&site, "home", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(home["class"].as_array().unwrap().len(), 7);
    assert!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .all(|c| c.path().starts_with("/ext-root/"))
    );
    let raw = f.call("raw_classes", "home", json!({})).await.unwrap();
    assert_eq!(raw["class"], home["class"]);
    let mut invalid = f.site("invalid-root");
    invalid["ext"] = json!("https://user:password@fixture.invalid/");
    assert!(
        f.spider
            .call(&invalid, "init", json!({}), 5.0, &CancellationToken::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn jianpian_category_preserves_raw_page_values_precedence_and_short_drama_branch() {
    let f = Fixture::new().await;
    let category=f.call("good","category",json!({"tid":"1 &?+","pg":"003","extend":{"area":"中 国&+","year":"全部","type":"剧情?","by":"","sort":"must-ignore","category_id":"ignored"}})).await.unwrap();
    let call = f.last();
    assert_eq!(call.path(), "/good/api/crumb/list");
    assert_eq!(
        call.query(),
        HashMap::from([
            ("fcate_pid".to_owned(), "1 &?+".to_owned()),
            ("area".to_owned(), "中 国&+".to_owned()),
            ("year".to_owned(), "全部".to_owned()),
            ("type".to_owned(), "剧情?".to_owned()),
            ("sort".to_owned(), "".to_owned()),
            ("page".to_owned(), "003".to_owned()),
            ("category_id".to_owned(), "".to_owned())
        ])
    );
    assert_eq!(category["page"], 3);
    assert_eq!(category["pagecount"], 4);
    assert_eq!(category["limit"], 15);
    assert_eq!(category["total"], i32::MAX);
    assert_eq!(decoded_id(&category["list"][0]["vod_id"])[3], "1 &?+");
    f.call(
        "good",
        "category",
        json!({"tid":"2","pg":"bad","extend":{"by":null,"sort":"score"}}),
    )
    .await
    .unwrap();
    assert_eq!(f.last().query()["sort"], "score");
    assert_eq!(f.last().query()["page"], "bad");
    let short=f.call("good","category",json!({"tid":"67","pg":"2","extend":{"category_id":"爱情 +&","by":"ignored","area":"ignored"}})).await.unwrap();
    assert_eq!(f.last().path(), "/good/api/crumb/shortList");
    assert_eq!(
        f.last().query(),
        HashMap::from([
            ("fcate_pid".to_owned(), "67".to_owned()),
            ("category_id".to_owned(), "爱情 +&".to_owned()),
            ("sort".to_owned(), "update".to_owned()),
            ("page".to_owned(), "2".to_owned())
        ])
    );
    assert_eq!(short["pagecount"], 2);
    assert_eq!(decoded_id(&short["list"][0]["vod_id"])[3], "67");
    f.call("good", "category", json!({"tid":"中文 +&/{pg}","pg":"4"}))
        .await
        .unwrap();
    assert_eq!(f.last().path(), "/good/api/v2/search/videoV2");
    assert_eq!(f.last().query()["key"], "中文 +&/");
}

#[tokio::test]
async fn jianpian_search_has_the_installed_paged_overload_and_safe_keyword_encoding() {
    let f = Fixture::new().await;
    let result = f
        .call(
            "good",
            "search",
            json!({"key":"空 格 &?+#😀","pg":"003","quick":true}),
        )
        .await
        .unwrap();
    assert_eq!(
        f.last().query(),
        HashMap::from([
            ("key".to_owned(), "空 格 &?+#😀".to_owned()),
            ("category_id".to_owned(), "88".to_owned()),
            ("page".to_owned(), "003".to_owned()),
            ("pageSize".to_owned(), "20".to_owned())
        ])
    );
    assert_eq!(result["list"].as_array().unwrap().len(), 1);
    for field in ["page", "pagecount", "limit", "total"] {
        assert!(result.get(field).is_none());
    }
    f.call("good", "search", json!({"key":"默认第一页"}))
        .await
        .unwrap();
    assert_eq!(f.last().query()["page"], "1");
}

#[tokio::test]
async fn jianpian_regular_detail_preserves_ftp_xg_and_every_line_with_exact_danmaku_index() {
    let f = Fixture::new().await;
    let id = detail_id(
        "作品 &?+",
        " 原片名$$$#😀 ",
        "https://cover.invalid/from-token.jpg",
        "1",
    );
    let detail = f
        .call("good", "detail", json!({"ids":[id.clone()]}))
        .await
        .unwrap();
    assert_eq!(f.last().path(), "/good/api/video/detailv2");
    assert_eq!(f.last().query()["id"], "作品 &?+");
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_id"], id);
    assert_eq!(vod["vod_name"], " 原片名$$$#😀 ");
    assert_eq!(vod["vod_pic"], "https://cover.invalid/from-token.jpg");
    assert_eq!(vod["vod_content"], "<p>详情简介</p>");
    assert_eq!(vod["vod_year"], "2026");
    assert_eq!(vod["vod_area"], "中国大陆");
    assert_eq!(vod["vod_actor"], "演员甲 演员乙");
    assert_eq!(vod["vod_play_from"], "主线$$$次线");
    let lines = episode_ids(&detail);
    assert_eq!(lines.iter().map(Vec::len).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(lines[0][0], format!("tvbox-xg:{FTP}"));
    assert_eq!(lines[0][1], MEDIA);
    assert!(
        vod["vod_play_url"]
            .as_str()
            .unwrap()
            .contains("第＃3＄集$jianpian-play:")
    );
    let before = f.calls.lock().unwrap().len();
    for (id, expected, index) in [
        (&lines[0][0], format!("tvbox-xg:{FTP}"), "1"),
        (&lines[0][1], MEDIA.to_owned(), "1"),
        (&lines[1][1], FRAGMENT.to_owned(), "2"),
        (&lines[1][2], "xg://opaque:unchanged".to_owned(), "3"),
    ] {
        let player = f
            .call("good", "player", json!({"id":id,"flag":"ignored"}))
            .await
            .unwrap();
        if expected.starts_with("tvbox-xg:") || expected.starts_with("xg:") {
            assert_eq!(player["url"], "");
            assert_eq!(player["jianpianMedia"]["kind"], "xg");
            assert_eq!(
                decode_query(&f.last().body),
                expected.strip_prefix("tvbox-xg:").unwrap_or(&expected)
            );
        } else {
            assert_eq!(player["url"], expected);
        }
        assert_eq!(player["parse"], 0);
        assert_eq!(
            player["sourceDanmaku"],
            json!({"kind":"match","title":" 原片名$$$#😀 ","index":index,"vodUrl":""})
        );
    }
    assert_eq!(f.calls.lock().unwrap().len(), before + 2);
}

#[tokio::test]
async fn jianpian_short_detail_keeps_raw_ftp_and_legacy_id_defaults() {
    let f = Fixture::new().await;
    let id = "short &?+$$$旧标题$$$https://cover.invalid/old.jpg$$$67";
    let detail = f.call("good", "detail", json!({"ids":[id]})).await.unwrap();
    assert_eq!(f.last().path(), "/good/api/detail");
    assert_eq!(f.last().query()["vid"], "short &?+");
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_play_from"], "常规线路");
    assert_eq!(vod["vod_content"], "短剧简介");
    assert!(vod.get("vod_year").is_none());
    assert!(vod.get("vod_actor").is_none());
    let lines = episode_ids(&detail);
    assert_eq!(lines[0], [FTP, MEDIA]);
    let player = f.call("good", "player", json!({"id":FTP})).await.unwrap();
    assert_eq!(player["url"], "");
    assert_eq!(player["jianpianMedia"]["kind"], "xg");
    assert_eq!(decode_query(&f.last().body), FTP);
    assert_eq!(player["sourceDanmaku"]["index"], "1");
    let legacy = f
        .call("good", "detail", json!({"ids":["plain-id"]}))
        .await
        .unwrap();
    assert_eq!(legacy["list"][0]["vod_name"], "plain-id");
    assert_eq!(legacy["list"][0]["vod_pic"], "");
    let vip = f
        .call("vip", "detail", json!({"ids":["plain-id"]}))
        .await
        .unwrap();
    assert_eq!(vip["list"][0]["vod_play_from"], "VIP备用");
    let no_lines = f
        .call("no_primary_lines", "detail", json!({"ids":["plain-id"]}))
        .await
        .unwrap();
    assert_eq!(no_lines["list"][0]["vod_play_from"], "");
    assert_eq!(no_lines["list"][0]["vod_play_url"], "");
}

#[tokio::test]
async fn jianpian_danmaku_cache_keeps_the_installed_six_thousand_entry_access_order() {
    let f = Fixture::new().await;
    f.call("lru", "detail", json!({"ids":["first"]}))
        .await
        .unwrap();
    let first = "https://media.invalid/0.mp4";
    let p = f.call("lru", "player", json!({"id":first})).await.unwrap();
    assert_eq!(p["sourceDanmaku"]["index"], "1");
    f.call("lru", "detail", json!({"ids":["next"]}))
        .await
        .unwrap();
    assert!(
        f.call("lru", "player", json!({"id":"https://media.invalid/1.mp4"}))
            .await
            .unwrap()
            .get("sourceDanmaku")
            .is_none()
    );
    assert!(
        f.call("lru", "player", json!({"id":first}))
            .await
            .unwrap()
            .get("sourceDanmaku")
            .is_some()
    );
    f.call("lru", "destroy", json!({})).await.unwrap();
    assert!(
        f.call("lru", "player", json!({"id":first}))
            .await
            .unwrap()
            .get("sourceDanmaku")
            .is_none()
    );
}

#[tokio::test]
async fn jianpian_invalid_inputs_and_upstream_budgets_fail_without_body_leakage() {
    let f = Fixture::new().await;
    for params in [
        json!({}),
        json!({"id":""}),
        json!({"id":"jianpian-play:%%%"}),
        json!({"id":"file:///private"}),
        json!({"id":"javascript:alert(1)"}),
        json!({"id":"https://user:password@media.invalid/a.mp4"}),
        json!({"id":"https://media.invalid/\nunsafe"}),
        json!({"id":"x".repeat(65537)}),
    ] {
        assert!(f.call("good", "player", params).await.is_err());
    }
    for params in [
        json!({"ids":[]}),
        json!({"ids":["a","b"]}),
        json!({"ids":["jianpian:%%%"]}),
        json!({"ids":[detail_id("","t","","0")]}),
    ] {
        assert!(f.call("good", "detail", params).await.is_err());
    }
    assert!(
        f.call("good", "search", json!({"key":"x".repeat(8193)}))
            .await
            .is_err()
    );
    assert!(
        f.call("good", "category", json!({"tid":"1","extend":[]}))
            .await
            .is_err()
    );
    let mut site = f.site("good");
    site["ext"] = json!({});
    assert!(
        f.spider
            .call(&site, "init", json!({}), 5.0, &CancellationToken::new())
            .await
            .is_err()
    );
    for mode in [
        "bad_json",
        "http_error",
        "huge",
        "too_many",
        "large_field",
        "bad_card",
    ] {
        let error = f.call(mode, "home", json!({})).await.unwrap_err();
        assert!(!format!("{error:#}").contains("private-upstream-body"));
    }
    assert!(
        f.call("many_episodes", "detail", json!({"ids":["plain"]}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn jianpian_timeout_cancel_destroy_and_cross_origin_redirect_are_enforced() {
    let f = Fixture::new().await;
    let started = Instant::now();
    assert!(
        f.spider
            .call(
                &f.site("slow"),
                "home",
                json!({}),
                1.0,
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(started.elapsed() < Duration::from_millis(2500));
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(&f.site("good"), "home", json!({}), 5.0, &cancel)
            .await
            .is_err()
    );
    let (running, destroy) = tokio::join!(f.call("slow_destroy", "home", json!({})), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        f.call("slow_destroy", "destroy", json!({})).await.unwrap()
    });
    assert!(format!("{:#}", running.unwrap_err()).contains("销毁"));
    assert_eq!(destroy["destroyed"], true);
    let error = f.call("redirect", "home", json!({})).await.unwrap_err();
    assert!(format!("{error:#}").contains("跨域"));
    assert!(
        !f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.path() == "/private")
    );
}

#[tokio::test]
async fn jianpian_p2s_mirror_resolves_and_proxies_exact_get_head_and_range_bytes() {
    assert_p2s_mirror_proxy_for_class("Jianpian").await;
}

#[tokio::test]
async fn jianpian_legacy_p2s_mirror_resolves_and_proxies_exact_get_head_and_range_bytes() {
    assert_p2s_mirror_proxy_for_class("JianPian").await;
}

async fn assert_p2s_mirror_proxy_for_class(class: &str) {
    let f = Fixture::new().await;
    let (media, key, site) = f.media_for_class("mirror-range", class);
    let raw_key = "ftp://peer.invalid/影片.mkv?key=a%2Fb+raw&other=%23原字节";
    let raw = crayon_core::spider::make_url(&key, "镜像", &format!("tvbox-xg:{raw_key}"));
    let playback = media
        .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(playback["ok"], true);
    let opaque = playback["url"].as_str().unwrap();
    assert!(opaque.starts_with("https://crayon-inline.invalid/native/"));
    for secret in [raw_key, "mirror-ref", "fixture-private", "jianpianMedia"] {
        assert!(!playback.to_string().contains(secret));
    }
    let query = f.last();
    assert_eq!(query.method, Method::POST);
    assert_eq!(query.path(), "/mirror-range/select");
    assert_eq!(
        query.query().get("action").map(String::as_str),
        Some("link2finfo")
    );
    assert_eq!(query.headers["content-type"], "application/octet-stream");
    assert_eq!(query.headers["accept"], "application/octet-stream");
    assert_eq!(query.headers["accept-encoding"], "identity");
    assert_eq!(decode_query(&query.body), raw_key);
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::new();
    let response = client
        .get(proxy.url(opaque))
        .header("Range", "bytes=13-97")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 13-97/4096");
    assert_eq!(response.headers()["content-length"], "85");
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        &media_bytes()[13..=97]
    );
    let response = client
        .head(proxy.url(opaque))
        .header("Range", "bytes=0-11")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 0-11/4096");
    assert_eq!(response.headers()["content-length"], "12");
    assert!(response.bytes().await.unwrap().is_empty());
    let response = client.get(proxy.url(opaque)).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-length"], "4096");
    assert_eq!(response.bytes().await.unwrap().as_ref(), media_bytes());
    let before_destroy = {
        let calls = f.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.path().ends_with("/select"))
                .count(),
            1
        );
        let mirrors = calls
            .iter()
            .filter(|call| call.path() == "/mirror/file")
            .collect::<Vec<_>>();
        assert_eq!(mirrors.len(), 3);
        for call in calls.iter() {
            for secret in [
                "authorization",
                "cookie",
                "x-private",
                "x-requested-with",
                "origin",
                "jpauth",
            ] {
                assert!(!call.headers.contains_key(secret), "{secret}");
            }
            if call.path().starts_with("/mirror/") {
                assert_eq!(call.headers["referer"], format!("{}/mirror-ref/", f.base));
                assert_eq!(call.headers["accept-encoding"], "identity");
            } else {
                assert!(!call.headers.contains_key("referer"));
            }
        }
        calls.len()
    };
    let destroyed = f
        .spider
        .call(&site, "destroy", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(destroyed["destroyed"], true);
    assert!(
        !client
            .get(proxy.url(opaque))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(f.calls.lock().unwrap().len(), before_destroy);
}

#[tokio::test]
async fn jianpian_xg_callbacks_refresh_only_registered_keys_and_reject_forged_or_destroyed_ids() {
    let f = Fixture::new().await;
    let first = f.call("guard", "player", json!({"id":FTP})).await.unwrap();
    let target = first["jianpianMedia"].clone();
    let second = f
        .call("guard", "player", json!({"id":format!("tvbox-xg:{FTP}")}))
        .await
        .unwrap();
    assert_eq!(second["jianpianMedia"], target);
    let before = f.calls.lock().unwrap().len();
    let params = json!({"target":target,"resource":null,"forceRefresh":false});
    let mirrored = f.call("guard", "media", params.clone()).await.unwrap();
    assert_eq!(mirrored["url"], format!("{}/mirror/file", f.base));
    assert_eq!(mirrored["size"], 4096);
    assert_eq!(
        mirrored["header"],
        json!({"Accept-Encoding":"identity","Referer":format!("{}/mirror-ref/",f.base)})
    );
    assert_eq!(f.calls.lock().unwrap().len(), before);
    let mut refreshed = params.clone();
    refreshed["forceRefresh"] = json!(true);
    assert_eq!(f.call("guard", "media", refreshed).await.unwrap(), mirrored);
    assert_eq!(decode_query(&f.last().body), FTP);
    let before = f.calls.lock().unwrap().len();
    for target in [
        json!({"kind":"xg","id":uuid::Uuid::new_v4().to_string()}),
        json!({"kind":"xg","id":"https://attacker.invalid/private"}),
        json!({"kind":"xg","id":target["id"],"url":format!("{}/private",f.base)}),
        json!({"kind":"remote","id":target["id"]}),
    ] {
        assert!(
            f.call(
                "guard",
                "media",
                json!({"target":target,"resource":null,"forceRefresh":true})
            )
            .await
            .is_err()
        );
    }
    let mut bad = params.clone();
    bad["resource"] = json!(format!("{}/private", f.base));
    assert!(f.call("guard", "media", bad).await.is_err());
    let mut bad = params.clone();
    bad["forceRefresh"] = json!("true");
    assert!(f.call("guard", "media", bad).await.is_err());
    assert_eq!(f.calls.lock().unwrap().len(), before);
    f.call("guard", "destroy", json!({})).await.unwrap();
    assert!(f.call("guard", "media", params).await.is_err());
    assert_eq!(f.calls.lock().unwrap().len(), before);
}

#[tokio::test]
async fn jianpian_peer_metadata_stays_opaque_and_refreshes_only_its_registered_key() {
    let f = Fixture::new().await;
    let raw = "ftp://peer.invalid/p2p-valid?key=a%2Fb+raw";
    let playback = f
        .call("peer-guard", "player", json!({"id":raw}))
        .await
        .unwrap();
    let target = playback["jianpianMedia"].clone();
    let id = target["id"].as_str().unwrap();
    assert_eq!(uuid::Uuid::parse_str(id).unwrap().to_string(), id);
    assert_eq!(target, json!({"kind":"xg","id":id}));
    assert_eq!(
        playback,
        json!({"parse":0,"playUrl":"","url":"","jianpianMedia":target})
    );
    let second = f
        .call(
            "peer-guard",
            "player",
            json!({"id":format!("tvbox-xg:{raw}")}),
        )
        .await
        .unwrap();
    assert_eq!(second["jianpianMedia"], target);
    let before = f.calls.lock().unwrap().len();
    let params = json!({"target":target,"resource":null,"forceRefresh":false});
    assert_eq!(
        f.call("peer-guard", "media", params.clone()).await.unwrap(),
        json!({"jianpianP2p":true,"size":4096})
    );
    assert_eq!(f.calls.lock().unwrap().len(), before);
    let mut refresh = params.clone();
    refresh["forceRefresh"] = json!(true);
    assert_eq!(
        f.call("peer-guard", "media", refresh).await.unwrap(),
        json!({"jianpianP2p":true,"size":4096})
    );
    assert_eq!(decode_query(&f.last().body), raw);
    let before = f.calls.lock().unwrap().len();
    for forged in [
        json!({"kind":"xg","id":uuid::Uuid::new_v4().to_string()}),
        json!({"kind":"xg","id":raw}),
        json!({"kind":"xg","id":id,"url":format!("{}/private",f.base)}),
        json!({"kind":"xg","id":id,"tracker":"127.0.0.1:8000"}),
        json!({"kind":"xg","id":id,"F":"forged","H":"forged"}),
        json!({"kind":"xg","id":id,"jianpianP2p":true}),
        json!({"kind":"http","id":id}),
    ] {
        assert!(
            f.call(
                "peer-guard",
                "media",
                json!({"target":forged,"resource":null,"forceRefresh":true})
            )
            .await
            .is_err()
        );
    }
    let mut subresource = params.clone();
    subresource["resource"] = json!(format!("{}/private", f.base));
    assert!(f.call("peer-guard", "media", subresource).await.is_err());
    assert!(
        f.call("another-peer-site", "media", params.clone())
            .await
            .is_err()
    );
    assert_eq!(f.calls.lock().unwrap().len(), before);
    f.call("peer-guard", "destroy", json!({})).await.unwrap();
    assert!(f.call("peer-guard", "media", params).await.is_err());
    assert_eq!(f.calls.lock().unwrap().len(), before);
}

#[tokio::test]
async fn jianpian_http_mirror_remains_preferred_when_peer_hashes_are_valid() {
    let f = Fixture::new().await;
    let playback = f
        .call(
            "peer-http",
            "player",
            json!({"id":"ftp://peer.invalid/p2p-http"}),
        )
        .await
        .unwrap();
    let media = f
        .call(
            "peer-http",
            "media",
            json!({"target":playback["jianpianMedia"]}),
        )
        .await
        .unwrap();
    assert_eq!(
        media,
        json!({
            "url":format!("{}/mirror/file",f.base),
            "header":{"Accept-Encoding":"identity","Referer":format!("{}/mirror-ref/",f.base)},
            "size":4096
        })
    );
}

#[tokio::test]
async fn jianpian_peer_proxy_head_and_unsatisfiable_range_use_validated_size() {
    assert_peer_proxy_metadata_for_class("Jianpian").await;
}

#[tokio::test]
async fn jianpian_legacy_peer_proxy_head_and_unsatisfiable_range_use_validated_size() {
    assert_peer_proxy_metadata_for_class("JianPian").await;
}

async fn assert_peer_proxy_metadata_for_class(class: &str) {
    let f = Fixture::new().await;
    let (media, key, _site) = f.media_for_class("peer-head", class);
    let raw = crayon_core::spider::make_url(&key, "line", "ftp://peer.invalid/p2p-valid");
    let playback = media
        .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
        .await
        .unwrap();
    let opaque = playback["url"].as_str().unwrap();
    assert!(!opaque.contains("peer.invalid"));
    assert!(!opaque.contains("jpp2p"));
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let url = proxy.url(opaque);
    let head = client.head(&url).send().await.unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()["content-length"], "4096");
    assert_eq!(head.headers()["accept-ranges"], "bytes");
    assert!(head.bytes().await.unwrap().is_empty());
    for range in ["bytes=4096-", "bytes=5000-6000"] {
        let response = client
            .get(&url)
            .header("Range", range)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(response.headers()["content-range"], "bytes */4096");
    }
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls.iter().all(|call| call.path().ends_with("/select")));
}

#[tokio::test]
async fn jianpian_proxy_cannot_turn_opaque_ids_into_arbitrary_mirror_requests() {
    let f = Fixture::new().await;
    let (media, key, site) = f.media("proxy-guard");
    let raw = crayon_core::spider::make_url(&key, "line", FTP);
    let playback = media
        .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
        .await
        .unwrap();
    let opaque = playback["url"].as_str().unwrap();
    let parsed = url::Url::parse(opaque).unwrap();
    let id = parsed.path().split('/').nth(2).unwrap();
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::new();
    let before = f.calls.lock().unwrap().len();
    let forged = opaque.replace(id, &uuid::Uuid::new_v4().to_string());
    assert_eq!(
        client
            .get(proxy.url(&forged))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let mut subresource = url::Url::parse(&proxy.url(&format!("{}/private", f.base))).unwrap();
    subresource
        .query_pairs_mut()
        .append_pair("native", &format!("{id}.0"));
    assert!(
        !client
            .get(subresource)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(f.calls.lock().unwrap().len(), before);
    f.spider
        .call(&site, "destroy", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        !client
            .get(proxy.url(opaque))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(f.calls.lock().unwrap().len(), before);
}

#[tokio::test]
async fn jianpian_binary_protocol_errors_and_peer_only_resources_fail_explicitly() {
    let f = Fixture::new().await;
    let (media, key, _site) = f.media("failures");
    for (name, expected) in [
        ("no-mirror", "缺少有效 P2P 元数据"),
        ("p2p-only", "缺少有效 P2P 元数据"),
        ("bad-crc", "CRC"),
        ("bad-framing", "framing"),
        ("not-found", "未找到"),
    ] {
        let target = format!("ftp://peer.invalid/{name}");
        let raw = crayon_core::spider::make_url(&key, "line", &target);
        let error = media
            .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
            .await
            .unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains(expected), "{name}: {error}");
        assert!(!error.contains("fixture-private"));
        assert_eq!(decode_query(&f.last().body), target);
    }
    assert!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| call.path().ends_with("/select"))
    );
}

#[tokio::test]
async fn jianpian_proxy_rejects_http_file_size_that_disagrees_with_p2s_metadata() {
    let f = Fixture::new().await;
    let (media, key, _site) = f.media("size-mismatch");
    let raw = crayon_core::spider::make_url(&key, "line", "ftp://peer.invalid/size-mismatch");
    let playback = media
        .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
        .await
        .unwrap();
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::new();
    for range in [None, Some("bytes=0-31")] {
        let mut request = client.get(proxy.url(playback["url"].as_str().unwrap()));
        if let Some(range) = range {
            request = request.header("Range", range);
        }
        let response = request.send().await.unwrap();
        assert!(!response.status().is_success());
        let body = response.text().await.unwrap();
        assert!(!body.contains("fixture-private"));
    }
    assert_eq!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.path() == "/mirror/file")
            .count(),
        2
    );
}

#[tokio::test]
async fn jianpian_p2s_cancellation_and_downstream_disconnect_stop_pending_work() {
    let f = Fixture::new().await;
    let (media, key, _site) = f.media("cancel");
    let cancel = CancellationToken::new();
    let cancel_later = cancel.clone();
    let calls = f.calls.clone();
    let raw = crayon_core::spider::make_url(&key, "line", "ftp://peer.invalid/slow-query");
    let options = json!({"siteKey":key});
    let started = Instant::now();
    let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(media.resolve(&raw, &options, &cancel), async move {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if !calls.lock().unwrap().is_empty() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            cancel_later.cancel();
        })
    })
    .await
    .expect("P2S cancellation must finish within its deadline");
    assert!(format!("{:#}", result.unwrap_err()).contains("取消"));
    assert!(started.elapsed() < Duration::from_secs(2));
    let raw = crayon_core::spider::make_url(&key, "line", "ftp://peer.invalid/slow-body");
    let token = CancellationToken::new();
    let playback = tokio::time::timeout(
        Duration::from_secs(3),
        media.resolve(&raw, &options, &token),
    )
    .await
    .expect("local mirror lookup must finish")
    .unwrap();
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let response = client
        .get(proxy.url(playback["url"].as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.bytes_stream();
    assert!(
        !tokio::time::timeout(Duration::from_secs(2), body.next())
            .await
            .expect("upstream must produce a media chunk")
            .unwrap()
            .unwrap()
            .is_empty()
    );
    drop(body);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if f.stopped.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("dropping downstream body must release the upstream mirror stream");
}
