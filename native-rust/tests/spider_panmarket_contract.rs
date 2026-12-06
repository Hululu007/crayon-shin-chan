use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use crayon_core::{
    accounts::{Accounts, Provider},
    http::Net,
    spider::{Spider, native_manifest, native_supported},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Write},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct State {
    calls: Vec<(String, Value, HeaderMap)>,
    mode: String,
    generation: usize,
    payload: Vec<u8>,
    name: String,
}
struct Fixture {
    base: String,
    state: Arc<Mutex<State>>,
    spider: Spider,
    store: Arc<Store>,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(
            *name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State { name: "应用 v1.2.3.apk".into(), payload: archive(&[("AndroidManifest.xml", br#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="fixture.application" android:versionName="1.2.3" android:versionCode="42"/>"#)]), ..State::default() }));
        let app = Router::new().fallback(any({
            let state=state.clone(); let base=base.clone();
            move |uri:Uri, headers:HeaderMap, bytes:Bytes| {
                let state=state.clone(); let base=base.clone();
                async move {
                    let query:serde_json::Map<String,Value> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).map(|(k,v)|(k.into_owned(),json!(v))).collect();
                    let body=serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
                    let (mode,payload,name)={let mut s=state.lock().unwrap(); s.calls.push((uri.path().into(),json!(query),headers.clone())); (s.mode.clone(),s.payload.clone(),s.name.clone())};
                    if uri.path()=="/config" {return axum::Json(json!({"sort":"asc","categories":[{"name":"远程夸克","url":"https://pan.quark.cn/s/share/folder/start"}]})).into_response();}
                    let path=uri.path().trim_start_matches("/quark").trim_start_matches("/uc");
                    let data=match path {
                        "/share/sharepage/token"=>json!({"stoken":"private-share-token","expire_time":4_102_444_800_u64}),
                        "/share/sharepage/detail"=>{
                            let parent=query.get("pdir_fid").and_then(Value::as_str).unwrap_or("0");
                            let rows=if mode=="chinese-sort" {json!([
                                {"fid":"file-shanghai","file_name":"上海.apk","share_fid_token":"sort-token"},
                                {"fid":"folder-guangzhou","file_name":"广州","dir":true},
                                {"fid":"file-ali","file_name":"阿里.apk","share_fid_token":"sort-token"},
                                {"fid":"folder-beijing","file_name":"北京","dir":true},
                                {"fid":"file-beijing","file_name":"北京.apk","share_fid_token":"sort-token"},
                                {"fid":"folder-ali","file_name":"阿里","dir":true},
                                {"fid":"file-guangzhou","file_name":"广州.apk","share_fid_token":"sort-token"},
                                {"fid":"folder-shanghai","file_name":"上海","dir":true}
                            ])}else if parent=="0" || parent=="start" { json!([{"fid":"file","file_name":name,"share_fid_token":"private-file-token","size":payload.len()},{"fid":"folder","file_name":"A 子目录","dir":true},{"fid":"text","file_name":"Z.txt","share_fid_token":"private-text-token","size":5}]) }else{json!([{"fid":"nested","file_name":"nested.pdf","share_fid_token":"nested-token","size":5}])};
                            return axum::Json(json!({"status":200,"code":0,"metadata":{"_total":rows.as_array().unwrap().len()},"data":{"list":rows}})).into_response();
                        }
                        "/file/sort"=>json!({"list":[{"fid":"owned-folder","file_name":"CrayonShinChan","dir":true}]}),
                        "/file"=>json!({"fid":"owned-folder"}),
                        "/share/sharepage/save"=>{
                            assert_eq!(body["fid_list"][0],"file");
                            assert_eq!(body["fid_token_list"][0],"private-file-token");
                            json!({"task_id":"task"})
                        }
                        "/task"=>json!({"status":2,"save_as":{"save_as_top_fids":["owned-file"]}}),
                        "/file/download"=>{let generation={let mut s=state.lock().unwrap(); s.generation+=1; s.generation}; json!([{"download_url":format!("{base}/download/{generation}?private-url-token=hidden")}])},
                        _ if path.starts_with("/download/")=>{
                            if mode=="expired" || (mode=="refresh" && path=="/download/1") {return (StatusCode::FORBIDDEN,"private-download-body").into_response();}
                            if mode=="redirect" {return (StatusCode::FOUND,[("location","http://127.0.0.1:1/private")],"").into_response();}
                            if mode=="length" {return payload[..payload.len()-1].to_vec().into_response();}
                            if mode=="encoded" {return ([("content-encoding","gzip")],payload).into_response();}
                            if mode=="bad-range" {return (StatusCode::PARTIAL_CONTENT,[("content-range",format!("bytes 1-{}/{}",payload.len(),payload.len()+1))],payload).into_response();}
                            if mode=="range-body" {
                                let length=payload.len();
                                let stream=futures_util::stream::once(async move {Ok::<_,std::io::Error>(Bytes::from(payload))});
                                return axum::response::Response::builder().status(StatusCode::PARTIAL_CONTENT).header("content-range",format!("bytes 0-{}/{}",length/2-1,length)).body(Body::from_stream(stream)).unwrap();
                            }
                            if mode=="range-short" {
                                let length=payload.len();
                                let offset=headers.get("range").and_then(|v|v.to_str().ok()).and_then(|v|v.strip_prefix("bytes=")).and_then(|v|v.strip_suffix('-')).and_then(|v|v.parse::<usize>().ok()).unwrap_or(0);
                                if offset>=length {return StatusCode::RANGE_NOT_SATISFIABLE.into_response();}
                                let chunk=if offset==0 {payload[..length/2].to_vec()}else{payload[offset..].to_vec()};
                                let stream=futures_util::stream::once(async move {Ok::<_,std::io::Error>(Bytes::from(chunk))});
                                return axum::response::Response::builder().status(StatusCode::PARTIAL_CONTENT).header("content-range",format!("bytes {offset}-{}/{}",length-1,length)).body(Body::from_stream(stream)).unwrap();
                            }
                            if matches!(mode.as_str(),"resume"|"range-ignored") {
                                let offset=headers.get("range").and_then(|v|v.to_str().ok()).and_then(|v|v.strip_prefix("bytes=")).and_then(|v|v.strip_suffix('-')).and_then(|v|v.parse::<usize>().ok()).unwrap_or(0);
                                if offset==0 {
                                    let length=payload.len();
                                    let stream=futures_util::stream::unfold(0,move|n|{let payload=payload.clone();async move{match n{0=>Some((Ok::<_,std::io::Error>(Bytes::copy_from_slice(&payload[..payload.len()/2])),1)),1=>{tokio::time::sleep(Duration::from_millis(30)).await;Some((Err(std::io::Error::other("fixture disconnect")),2))},_=>None}}});
                                    return axum::response::Response::builder().header("content-length",length).body(Body::from_stream(stream)).unwrap();
                                }
                                if mode=="resume" {return (StatusCode::PARTIAL_CONTENT,[("content-range",format!("bytes {offset}-{}/{}",payload.len()-1,payload.len()))],payload[offset..].to_vec()).into_response();}
                            }
                            if mode=="slow" {
                                let stream=futures_util::stream::unfold(0,move|n|{let payload=payload.clone();async move{if n>1 {None}else{if n==1 {tokio::time::sleep(Duration::from_secs(3)).await;} Some((Ok::<_,std::io::Error>(Bytes::copy_from_slice(if n==0 {&payload[..payload.len()/2]}else{&payload[payload.len()/2..]})),n+1))}}});
                                return axum::response::Response::builder().header("content-length",state.lock().unwrap().payload.len()).body(Body::from_stream(stream)).unwrap();
                            }
                            return ([("content-type","application/octet-stream")],payload).into_response();
                        }
                        _=>return (StatusCode::NOT_FOUND,"fixture endpoint missing").into_response(),
                    };
                    axum::Json(json!({"status":200,"code":0,"data":data})).into_response()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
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
            state,
            spider: Spider::new(store.clone(), Net::new().unwrap()),
            store,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"market-fixture","spiderClass":"com.github.catvod.spider.PanMarket","ext":{"categories":[{"name":"夸克","url":"https://pan.quark.cn/s/share"},{"name":"UC","url":"https://drive.uc.cn/s/share/folder/start"},{"name":"unsupported","url":"https://attacker.invalid/s/share"}]},"native":{"quarkBaseUrl":format!("{}/quark/",self.base),"ucBaseUrl":format!("{}/uc/",self.base)},"header":{"Cookie":"site-private","Authorization":"site-private","X-Private":"site-private"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(
                &self.site(),
                method,
                params,
                10.0,
                &CancellationToken::new(),
            )
            .await
    }
    async fn directory(&self, provider: &str) -> Value {
        self.call(
            "category",
            json!({"tid":format!("dir|{provider}|share|0|应用"),"pg":"1","extend":{"sort":"asc"}}),
        )
        .await
        .unwrap()
    }
    async fn download_id(&self) -> String {
        let rows = self.directory("quark").await;
        rows["list"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["vod_id"]
                    .as_str()
                    .unwrap()
                    .starts_with("download|quark|share|file|")
            })
            .unwrap()["vod_id"]
            .as_str()
            .unwrap()
            .into()
    }
}

#[tokio::test]
async fn panmarket_registers_exact_class_with_no_live_claim_or_external_runtime() {
    let f = Fixture::new().await;
    assert!(native_supported(&f.site()));
    let manifest = native_manifest(&f.site()).unwrap();
    assert_eq!(manifest["id"], "panmarket");
    assert_eq!(manifest["liveVerified"], false);
    for class in [
        "PanMarket",
        "csp_PanMarket",
        "com.github.catvod.spider.PanMarketOther",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
    assert!(f.call("homeVideo", json!({})).await.is_err());
    assert!(f.call("search", json!({"key":"x"})).await.is_err());
}

#[tokio::test]
async fn home_recommendations_nested_directories_and_sort_match_the_fixed_archive() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"recommend","type_name":"推荐应用"}])
    );
    assert_eq!(home["filters"]["recommend"][0]["value"][0]["v"], "desc");
    let recommend = f
        .call("category", json!({"tid":"recommend","pg":"9"}))
        .await
        .unwrap();
    assert_eq!(recommend["total"], 2);
    assert!(
        recommend["list"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["vod_id"] == "dir|uc|share|start|UC")
    );
    assert!(!f.store.root.join("downloads").exists());
    for provider in ["quark", "uc"] {
        let listed = f.directory(provider).await;
        assert_eq!(listed["list"][0]["vod_name"], "A 子目录");
        assert!(listed["list"][1]["fileType"].is_string());
        let child = listed["list"][0]["vod_id"].as_str().unwrap();
        let nested = f.call("category", json!({"tid":child})).await.unwrap();
        assert_eq!(nested["list"][0]["vod_name"], "nested.pdf");
    }
    let home = f.call("home", json!({})).await.unwrap();
    assert_eq!(home["filters"]["recommend"][0]["value"][0]["v"], "asc");
}

#[tokio::test]
async fn chinese_pinyin_collation_sorts_recommendations_and_keeps_directories_first_both_ways() {
    let f = Fixture::new().await;
    f.state.lock().unwrap().mode = "chinese-sort".into();
    let mut site = f.site();
    site["ext"]["categories"] = json!([
        {"name":"上海","url":"https://pan.quark.cn/s/shanghai"},
        {"name":"广州","url":"https://drive.uc.cn/s/guangzhou"},
        {"name":"阿里","url":"https://pan.quark.cn/s/ali"},
        {"name":"北京","url":"https://drive.uc.cn/s/beijing"}
    ]);
    for (sort, expected) in [
        ("asc", ["阿里", "北京", "广州", "上海"]),
        ("desc", ["上海", "广州", "北京", "阿里"]),
    ] {
        let recommendations = f
            .spider
            .call(
                &site,
                "category",
                json!({"tid":"recommend","extend":{"sort":sort}}),
                5.0,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let names = |value: &Value| {
            value["list"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["vod_name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&recommendations), expected);
        for provider in ["quark", "uc"] {
            let directory = f
                .spider
                .call(
                    &site,
                    "category",
                    json!({"tid":format!("dir|{provider}|share|0|应用"),"extend":{"sort":sort}}),
                    5.0,
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            let expected_directory = expected
                .iter()
                .map(|name| (*name).to_owned())
                .chain(expected.iter().map(|name| format!("{name}.apk")))
                .collect::<Vec<_>>();
            assert_eq!(names(&directory), expected_directory);
            assert!(
                directory["list"].as_array().unwrap()[..4]
                    .iter()
                    .all(|row| row["isDirectory"] == true)
            );
        }
    }
    assert!(!f.store.root.join("downloads").exists());
}

#[tokio::test]
async fn explicit_action_streams_and_validates_apk_metadata_without_installing_or_leaking() {
    let f = Fixture::new().await;
    let id = f.download_id().await;
    let detail = f.call("detail", json!({"ids":[id]})).await.unwrap();
    assert_eq!(detail["list"][0]["vod_name"], "应用 v1.2.3.apk");
    assert!(!f.store.root.join("downloads").exists());
    let result = f.call("action", json!({"action":id})).await.unwrap();
    assert_eq!(result["status"], "completed");
    let d = &result["download"];
    assert_eq!(d["archiveValidation"], "verified");
    assert_eq!(d["apk"]["package"], "fixture.application");
    assert_eq!(d["apk"]["versionName"], "1.2.3");
    assert_eq!(d["apk"]["versionCode"], 42);
    assert_eq!(d["installSupported"], false);
    assert_eq!(d["executed"], false);
    assert!(d["path"].is_null());
    let id = d["id"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(id).is_ok());
    assert_eq!(d["storedName"], format!("{id}.apk"));
    let path = f
        .store
        .root
        .join("downloads/panmarket")
        .join(d["storedName"].as_str().unwrap());
    assert_eq!(
        std::fs::read(&path).unwrap(),
        f.state.lock().unwrap().payload
    );
    assert_eq!(d["sha256"].as_str().unwrap().len(), 64);
    assert!(!result.to_string().contains("private"));
    let s = f.state.lock().unwrap();
    let download = s
        .calls
        .iter()
        .find(|(p, _, _)| p.starts_with("/download/"))
        .unwrap();
    assert!(download.2.get("cookie").is_none());
    assert!(download.2.get("authorization").is_none());
    assert!(download.2.get("x-private").is_none());
    assert_eq!(download.2["range"], "bytes=0-");
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );
}

#[tokio::test]
async fn expired_url_is_refetched_once_and_failed_archives_leave_no_part_file() {
    let f = Fixture::new().await;
    f.state.lock().unwrap().mode = "refresh".into();
    let id = f.download_id().await;
    assert_eq!(
        f.call("action", json!({"action":id})).await.unwrap()["status"],
        "completed"
    );
    assert_eq!(f.state.lock().unwrap().generation, 2);
    let f = Fixture::new().await;
    f.state.lock().unwrap().payload = b"not an apk archive".to_vec();
    let id = f.download_id().await;
    let error = f.call("action", json!({"action":id})).await.unwrap_err();
    assert!(!error.to_string().contains("private"));
    assert_eq!(
        std::fs::read_dir(f.store.root.join("downloads/panmarket"))
            .unwrap()
            .count(),
        0
    );
    assert!(f.state.lock().unwrap().generation <= 2);
}

#[tokio::test]
async fn remote_ext_is_read_as_json_without_forwarding_source_credentials_and_sort_persists() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["ext"] = json!(format!("{}/config", f.base));
    site["native"]["baseUrl"] = json!(format!("{}/", f.base));
    let home = f
        .spider
        .call(&site, "home", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(home["filters"]["recommend"][0]["value"][0]["v"], "asc");
    let recommend = f
        .spider
        .call(
            &site,
            "category",
            json!({"tid":"market","extend":{"sort":"asc"}}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        recommend["list"][0]["vod_id"],
        "dir|quark|share|start|%E8%BF%9C%E7%A8%8B%E5%A4%B8%E5%85%8B"
    );
    {
        let calls = f.state.lock().unwrap();
        assert_eq!(
            calls
                .calls
                .iter()
                .filter(|(p, _, _)| p == "/config")
                .count(),
            1
        );
        let headers = &calls.calls[0].2;
        assert!(headers.get("cookie").is_none());
        assert!(headers.get("authorization").is_none());
        assert!(headers.get("x-private").is_none());
    }
    let home = f.call("home", json!({})).await.unwrap();
    assert_eq!(home["filters"]["recommend"][0]["value"][0]["v"], "asc");
}

#[tokio::test]
async fn interrupted_download_resumes_valid_ranges_and_restarts_if_server_ignores_range() {
    for mode in ["resume", "range-ignored"] {
        let f = Fixture::new().await;
        f.state.lock().unwrap().mode = mode.into();
        let id = f.download_id().await;
        let result = f.call("action", json!({"action":id})).await.unwrap();
        assert_eq!(result["status"], "completed");
        let state = f.state.lock().unwrap();
        assert_eq!(state.generation, 1);
        let requests = state
            .calls
            .iter()
            .filter(|(p, _, _)| p.starts_with("/download/"))
            .collect::<Vec<_>>();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].2["range"], "bytes=0-");
        assert_eq!(
            requests[1].2["range"],
            format!("bytes={}-", state.payload.len() / 2)
        );
        let path = f
            .store
            .root
            .join("downloads/panmarket")
            .join(result["download"]["storedName"].as_str().unwrap());
        assert_eq!(std::fs::read(path).unwrap(), state.payload);
    }
}

#[tokio::test]
async fn clean_eof_short_range_body_is_rejected_instead_of_silently_resumed() {
    let f = Fixture::new().await;
    f.state.lock().unwrap().mode = "range-short".into();
    let id = f.download_id().await;
    let result = f.call("action", json!({"action":id})).await;
    assert!(
        result.is_err(),
        "a cleanly ended HTTP range must contain its entire declared segment"
    );
    assert_eq!(f.state.lock().unwrap().generation, 2);
    assert_eq!(
        std::fs::read_dir(f.store.root.join("downloads/panmarket"))
            .unwrap()
            .count(),
        0
    );
    let state = f.state.lock().unwrap();
    let downloads = state
        .calls
        .iter()
        .filter(|(path, _, _)| path.starts_with("/download/"))
        .collect::<Vec<_>>();
    assert_eq!(downloads.len(), 2);
    assert!(
        downloads
            .iter()
            .all(|(_, _, headers)| headers["range"] == "bytes=0-")
    );
}

#[tokio::test]
async fn http_lengths_ranges_encodings_and_redirects_fail_closed_after_one_url_refresh() {
    for mode in [
        "length",
        "bad-range",
        "range-body",
        "encoded",
        "redirect",
        "expired",
    ] {
        let f = Fixture::new().await;
        f.state.lock().unwrap().mode = mode.into();
        let id = f.download_id().await;
        let error = f.call("action", json!({"action":id})).await.unwrap_err();
        assert!(!format!("{error:#}").contains("private"));
        assert_eq!(f.state.lock().unwrap().generation, 2);
        assert_eq!(
            std::fs::read_dir(f.store.root.join("downloads/panmarket"))
                .unwrap()
                .count(),
            0
        );
        assert_eq!(
            f.call("action", json!({"action":"downloads"}))
                .await
                .unwrap()["list"][0]["status"],
            "failed"
        );
    }
}

#[tokio::test]
async fn apk_zip_crc_and_feimao_local_jar_md5_are_verified_as_data() {
    let f = Fixture::new().await;
    let jar = b"fixture inert jar bytes";
    let config =
        json!({"spider":format!("./spider.jar;md5;{:x}",md5::compute(jar)),"version":"20261205"})
            .to_string();
    {
        let mut state = f.state.lock().unwrap();
        state.name = "肥猫20261205.zip".into();
        state.payload = archive(&[
            ("bundle/config.json", config.as_bytes()),
            ("bundle/spider.jar", jar),
        ]);
    }
    let id = f.download_id().await;
    let result = f.call("action", json!({"action":id})).await.unwrap();
    assert_eq!(result["download"]["jarMd5Verified"], true);
    assert_eq!(result["download"]["version"], "20261205");
    assert_eq!(result["download"]["activated"], false);
    assert_eq!(
        std::fs::read_dir(f.store.root.join("downloads/panmarket"))
            .unwrap()
            .count(),
        1
    );
    assert!(!f.store.root.join("bundle").exists());
    for bad in [
        "crc",
        "missing-manifest",
        "traversal",
        "duplicate",
        "bad-md5",
    ] {
        let f = Fixture::new().await;
        {
            let mut state = f.state.lock().unwrap();
            match bad {
                "crc" => {
                    let offset = state
                        .payload
                        .windows(b"fixture.application".len())
                        .position(|v| v == b"fixture.application")
                        .unwrap();
                    state.payload[offset] ^= 1;
                }
                "missing-manifest" => state.payload = archive(&[("empty.txt", b"inert")]),
                "traversal" => {
                    state.name = "archive.zip".into();
                    state.payload = archive(&[("../../outside", b"inert")]);
                }
                "duplicate" => {
                    state.name = "archive.zip".into();
                    state.payload = archive(&[("same.txt", b"one"), ("SAME.txt", b"two")]);
                }
                "bad-md5" => {
                    state.name = "肥猫20261205.zip".into();
                    state.payload = archive(&[
                        (
                            "config.json",
                            br#"{"spider":"./spider.jar;md5;00000000000000000000000000000000"}"#,
                        ),
                        ("spider.jar", jar),
                    ]);
                }
                _ => unreachable!(),
            }
        }
        let id = f.download_id().await;
        assert!(
            f.call("action", json!({"action":id})).await.is_err(),
            "{bad}"
        );
        assert_eq!(
            std::fs::read_dir(f.store.root.join("downloads/panmarket"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[tokio::test]
async fn arbitrary_file_downloads_stream_beyond_api_body_limit_and_never_replace_existing_files() {
    let f = Fixture::new().await;
    {
        let mut state = f.state.lock().unwrap();
        state.name = "../../CON:danger.exe".into();
        state.payload = vec![0x47; 9 * 1024 * 1024];
    }
    let id = f.download_id().await;
    let one = f.call("action", json!({"action":id})).await.unwrap();
    let two = f.call("action", json!({"action":id})).await.unwrap();
    assert_eq!(one["download"]["size"], 9 * 1024 * 1024);
    assert_ne!(one["download"]["storedName"], two["download"]["storedName"]);
    assert_eq!(one["download"]["archiveValidation"], "notApplicable");
    let dir = f.store.root.join("downloads/panmarket");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    assert!(std::fs::read_dir(dir).unwrap().all(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_str()
            .unwrap()
            .ends_with(".exe")
    }));
    assert_eq!(
        f.call("action", json!({"action":"downloads"}))
            .await
            .unwrap()["list"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

async fn wait_for_progress(f: &Fixture) -> String {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let result = f
                .call("action", json!({"action":"downloads"}))
                .await
                .unwrap();
            if let Some(job) = result["list"].as_array().unwrap().iter().find(|job| {
                job["bytes"].as_u64().unwrap_or(0) > 0 && job["status"] == "downloading"
            }) {
                return job["id"].as_str().unwrap().into();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn progress_cancel_request_cancel_and_destroy_close_streams_and_remove_part_files() {
    for mode in ["action", "request", "destroy"] {
        let f = Fixture::new().await;
        f.state.lock().unwrap().mode = "slow".into();
        let id = f.download_id().await;
        let token = CancellationToken::new();
        let site = f.site();
        let download = f
            .spider
            .call(&site, "action", json!({"action":id}), 10.0, &token);
        let cancel = async {
            let job = wait_for_progress(&f).await;
            let files = std::fs::read_dir(f.store.root.join("downloads/panmarket"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            assert_eq!(files, vec![format!("{job}.download.part")]);
            match mode {
                "action" => assert_eq!(
                    f.call("action", json!({"action":format!("cancelDownload|{job}")}))
                        .await
                        .unwrap()["cancelled"],
                    true
                ),
                "request" => token.cancel(),
                "destroy" => assert_eq!(
                    f.call("destroy", json!({})).await.unwrap()["destroyed"],
                    true
                ),
                _ => unreachable!(),
            }
        };
        let (result, ()) = tokio::join!(download, cancel);
        assert!(result.is_err());
        assert_eq!(
            std::fs::read_dir(f.store.root.join("downloads/panmarket"))
                .unwrap()
                .count(),
            0
        );
        if mode != "destroy" {
            assert_eq!(
                f.call("action", json!({"action":"downloads"}))
                    .await
                    .unwrap()["list"][0]["status"],
                "cancelled"
            );
        }
    }
}

#[tokio::test]
async fn unlisted_or_stale_actions_cannot_use_forged_tokens_names_or_download_paths() {
    let f = Fixture::new().await;
    let before = f.state.lock().unwrap().calls.len();
    for action in [
        "download|quark|share|file|forged|evil.apk",
        "download|unknown|share|file||evil.apk",
        "download|quark|share|file||%GG",
        "cancelDownload|../../file",
    ] {
        assert!(f.call("action", json!({"action":action})).await.is_err());
    }
    assert_eq!(f.state.lock().unwrap().calls.len(), before);
    assert!(!f.store.root.join("downloads").exists());
    let id = f.download_id().await;
    let mut parts = id.split('|').map(str::to_owned).collect::<Vec<_>>();
    parts[4] = "attacker-token".into();
    parts[5] = "..%2F..%2Foutside.exe".into();
    let output = f
        .call("action", json!({"action":parts.join("|")}))
        .await
        .unwrap();
    assert_eq!(output["download"]["name"], "应用 v1.2.3.apk");
    assert!(
        output["download"]["storedName"]
            .as_str()
            .unwrap()
            .ends_with(".apk")
    );
    Accounts::new(f.store.clone())
        .clear(Provider::Quark)
        .unwrap();
    let count = f.state.lock().unwrap().calls.len();
    assert!(f.call("action", json!({"action":id})).await.is_err());
    assert_eq!(f.state.lock().unwrap().calls.len(), count);
}

#[tokio::test]
async fn account_switch_during_stream_prevents_publication_of_the_old_download() {
    let f = Fixture::new().await;
    f.state.lock().unwrap().mode = "slow".into();
    let id = f.download_id().await;
    let change = async {
        wait_for_progress(&f).await;
        Accounts::new(f.store.clone())
            .set_primary(Provider::Quark, "__pus=new-account")
            .unwrap();
    };
    let (result, ()) = tokio::join!(f.call("action", json!({"action":id})), change);
    assert!(result.is_err());
    assert_eq!(
        std::fs::read_dir(f.store.root.join("downloads/panmarket"))
            .unwrap()
            .count(),
        0
    );
}

fn binary_apk_manifest(utf8: bool) -> Vec<u8> {
    let strings = [
        "manifest",
        "package",
        "versionName",
        "versionCode",
        "fixture.binary",
        "4.5.6",
    ];
    let mut pool = Vec::new();
    let mut offsets = Vec::new();
    for value in strings {
        offsets.push(pool.len() as u32);
        if utf8 {
            pool.push(value.encode_utf16().count() as u8);
            pool.push(value.len() as u8);
            pool.extend_from_slice(value.as_bytes());
            pool.push(0);
        } else {
            pool.extend_from_slice(&(value.encode_utf16().count() as u16).to_le_bytes());
            for unit in value.encode_utf16() {
                pool.extend_from_slice(&unit.to_le_bytes());
            }
            pool.extend_from_slice(&0_u16.to_le_bytes());
        }
    }
    let pool_start = 28 + offsets.len() * 4;
    while (pool_start + pool.len()) % 4 != 0 {
        pool.push(0);
    }
    let mut chunk = Vec::new();
    chunk.extend_from_slice(&1_u16.to_le_bytes());
    chunk.extend_from_slice(&28_u16.to_le_bytes());
    chunk.extend_from_slice(&((pool_start + pool.len()) as u32).to_le_bytes());
    for value in [
        strings.len() as u32,
        0,
        if utf8 { 0x100 } else { 0 },
        pool_start as u32,
        0,
    ] {
        chunk.extend_from_slice(&value.to_le_bytes());
    }
    for offset in offsets {
        chunk.extend_from_slice(&offset.to_le_bytes());
    }
    chunk.extend_from_slice(&pool);
    let mut element = Vec::new();
    element.extend_from_slice(&0x102_u16.to_le_bytes());
    element.extend_from_slice(&16_u16.to_le_bytes());
    element.extend_from_slice(&96_u32.to_le_bytes());
    for value in [1, u32::MAX, u32::MAX, 0] {
        element.extend_from_slice(&value.to_le_bytes());
    }
    for value in [20_u16, 20, 3, 0, 0, 0] {
        element.extend_from_slice(&value.to_le_bytes());
    }
    for (name, value, kind) in [(1_u32, 4_u32, 3_u8), (2, 5, 3), (3, 314, 0x10)] {
        for value in [u32::MAX, name, u32::MAX] {
            element.extend_from_slice(&value.to_le_bytes());
        }
        element.extend_from_slice(&8_u16.to_le_bytes());
        element.push(0);
        element.push(kind);
        element.extend_from_slice(&value.to_le_bytes());
    }
    assert_eq!(element.len(), 96);
    let mut result = Vec::new();
    result.extend_from_slice(&3_u16.to_le_bytes());
    result.extend_from_slice(&8_u16.to_le_bytes());
    result.extend_from_slice(&((8 + chunk.len() + element.len()) as u32).to_le_bytes());
    result.extend_from_slice(&chunk);
    result.extend_from_slice(&element);
    result
}

#[tokio::test]
async fn deflated_apks_read_utf8_and_utf16_binary_manifest_versions_in_rust() {
    for utf8 in [true, false] {
        let f = Fixture::new().await;
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            "AndroidManifest.xml",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(&binary_apk_manifest(utf8)).unwrap();
        f.state.lock().unwrap().payload = zip.finish().unwrap().into_inner();
        let id = f.download_id().await;
        let result = f.call("action", json!({"action":id})).await.unwrap();
        assert_eq!(result["download"]["apk"]["package"], "fixture.binary");
        assert_eq!(result["download"]["apk"]["versionName"], "4.5.6");
        assert_eq!(result["download"]["apk"]["versionCode"], 314);
    }
}

#[tokio::test]
async fn uc_download_uses_the_same_native_manager_and_anonymous_listing_cannot_download() {
    let f = Fixture::new().await;
    let directory = f.directory("uc").await;
    let id = directory["list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["vod_id"]
                .as_str()
                .unwrap()
                .starts_with("download|uc|share|file|")
        })
        .unwrap()["vod_id"]
        .as_str()
        .unwrap();
    let result = f.call("action", json!({"action":id})).await.unwrap();
    assert_eq!(result["download"]["archiveValidation"], "verified");
    assert!(
        f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|(path, _, _)| path == "/uc/file/download")
    );
    let f = Fixture::new().await;
    Accounts::new(f.store.clone())
        .clear(Provider::Quark)
        .unwrap();
    let id = f.download_id().await;
    let calls = f.state.lock().unwrap().calls.len();
    let error = f.call("action", json!({"action":id})).await.unwrap_err();
    assert!(error.to_string().contains("登录"));
    assert_eq!(f.state.lock().unwrap().calls.len(), calls);
    assert!(!f.store.root.join("downloads").exists());
}
