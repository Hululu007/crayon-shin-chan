use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use base64::Engine;
use crayon_core::{
    accounts::{Accounts, Provider},
    catalogue::Catalogue,
    media::Media,
    model::s,
    sources::Sources,
    storage::Store,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Write,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;
#[path = "desktop_fixture/flv.rs"]
mod flv;

#[derive(Clone)]
struct Fixture {
    base: String,
    media: String,
    flv: Arc<flv::Sample>,
    client: reqwest::Client,
    stats: Arc<Stats>,
    shutdown: CancellationToken,
}

#[derive(Default)]
struct Stats {
    ai_text: AtomicUsize,
    ai_visual: AtomicUsize,
    frames: AtomicUsize,
    comments: AtomicUsize,
    dash_video: AtomicUsize,
    dash_audio: AtomicUsize,
    flv_resolves: AtomicUsize,
    flv_segments: [AtomicUsize; 2],
    flv_remount_first_marker: AtomicUsize,
    quality: [AtomicUsize; 3],
    market_listings: AtomicUsize,
    market_downloads: AtomicUsize,
    market_retry_downloads: AtomicUsize,
}
impl Stats {
    fn record_flv_resolution(&self) -> Result<()> {
        if self.flv_resolves.fetch_add(1, Ordering::AcqRel) == 1 {
            let baseline = self.flv_segments[0].load(Ordering::Acquire);
            // Zero means the second plan was never observed, even when its baseline is zero.
            let marker = baseline.checked_add(1).context("FLV 夹具请求计数溢出")?;
            self.flv_remount_first_marker
                .store(marker, Ordering::Release);
        }
        Ok(())
    }
    fn verify_flv_remount_request(&self) -> Result<()> {
        let marker = self.flv_remount_first_marker.load(Ordering::Acquire);
        let baseline = marker
            .checked_sub(1)
            .context("隔离 no-store 夹具未记录第二次 FLV 解析的第一段请求基线")?;
        let current = self.flv_segments[0].load(Ordering::Acquire);
        ensure!(
            current > baseline,
            "隔离 no-store 夹具未观测到重挂解析后新的第一段请求：基线 {baseline}，末值 {current}"
        );
        Ok(())
    }
}

async fn config(State(fixture): State<Fixture>) -> Json<Value> {
    Json(
        json!({"sites":[{"key":"rust-fixture","name":"Rust 本地验收源","type":"cms","api":format!("{}/api",fixture.base)},
        {"key":"rust-subtitle","name":"Rust 原生字幕验收源","type":3,"api":"csp_Czsapp","native":{"baseUrl":format!("{}/cz/",fixture.base)},"enabled":true},
        {"key":"rust-dash","name":"Rust Bili DASH / 双段 FLV 验收源","type":3,"api":"csp_Bili","native":{"baseUrl":format!("{}/bili/",fixture.base)},"ext":{"cookie":"fixture-only=1","type":"电影"},"enabled":true},
        {"key":"rust-quality","name":"Rust AppYQK 多地址验收源","type":3,"api":"csp_AppYQK","native":{"baseUrl":format!("{}/yqk/",fixture.base)},"enabled":true},
        {"key":"rust-accounts","name":"Rust Config 账号验收源","type":3,"api":"csp_Config","enabled":true},
        {"key":"rust-market","name":"Rust PanMarket 下载验收源","type":3,"api":"csp_PanMarket","native":{"quarkBaseUrl":format!("{}/market/",fixture.base)},"ext":{"categories":[{"name":"本地目录：读取重试与下载验收","url":"https://pan.quark.cn/s/desktop-fixture"}]},"enabled":true}],
        "lives":[{"name":"Rust 本地直播列表","url":format!("{}/live.txt",fixture.base)}],
        "tvboxDesktop":{"home":{"sections":[{"title":"Rust 原生验收栏目","site":"rust-fixture"},{"title":"Rust 字幕验收栏目","site":"rust-subtitle"},{"title":"Rust 双轨 DASH 验收栏目","site":"rust-dash"},{"title":"Rust 账号设置验收","site":"rust-accounts"},{"title":"Rust 网盘下载验收","site":"rust-market"}]}}}),
    )
}

async fn catalogue(
    State(fixture): State<Fixture>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<Value> {
    let mut film = json!({"vod_id":"rust-film","vod_name":"Rust 桌面验收影片","type_id":"1","type_name":"电影",
        "vod_pic":"","vod_year":"2026","vod_remarks":"本地目录 · 公共测试媒体",
        "vod_content":"此条目由本机 Rust 测试服务器提供，用于验证搜索、分类、详情、播放与历史。"});
    if query.contains_key("ids") {
        film["vod_play_from"] = json!("公共测试线路");
        film["vod_play_url"] = json!(format!(
            "第1集{}{}#第2集{}{}",
            '$', fixture.media, '$', fixture.media
        ));
    }
    Json(json!({"code":1,"page":1,"pagecount":1,"limit":20,"total":1,
        "class":[{"type_id":"1","type_name":"电影"}],"list":[film]}))
}

async fn live(State(fixture): State<Fixture>) -> String {
    format!("Rust 本地验收,#genre#\n公共测试直播,{}\n", fixture.media)
}

async fn market_api(State(fixture): State<Fixture>, uri: Uri, body: Bytes) -> Response {
    let query = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .collect::<HashMap<_, _>>();
    let input = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    if let Some(file) = uri.path().strip_prefix("/market/download/") {
        if !matches!(file, "file" | "slow" | "retry" | "nested") {
            return StatusCode::NOT_FOUND.into_response();
        }
        fixture
            .stats
            .market_downloads
            .fetch_add(1, Ordering::Relaxed);
        if file == "retry"
            && fixture
                .stats
                .market_retry_downloads
                .fetch_add(1, Ordering::Relaxed)
                < 2
        {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let body = if file == "slow" {
            Body::from_stream(futures_util::stream::unfold(0, move |index| {
                let shutdown = fixture.shutdown.clone();
                async move {
                    match index {
                        0 => Some((Ok::<_, std::io::Error>(Bytes::from_static(b"he")), 1)),
                        1 => tokio::select! {
                            _ = shutdown.cancelled() => None,
                            _ = tokio::time::sleep(Duration::from_secs(20)) => Some((Ok(Bytes::from_static(b"llo")), 2)),
                        },
                        _ => None,
                    }
                }
            }))
        } else {
            Body::from("hello")
        };
        return Response::builder()
            .header("content-length", 5)
            .body(body)
            .unwrap();
    }
    let data = match uri.path() {
        "/market/share/sharepage/token" => {
            json!({"stoken":"local-fixture-share-token","expire_time":4_102_444_800_u64})
        }
        "/market/share/sharepage/detail" => {
            if fixture
                .stats
                .market_listings
                .fetch_add(1, Ordering::Relaxed)
                == 0
            {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let rows = if query.get("pdir_fid").is_some_and(|value| value == "folder") {
                json!([{"fid":"nested","file_name":"子目录说明.txt","share_fid_token":"local-fixture-nested-token","size":5}])
            } else {
                json!([
                    {"fid":"folder","file_name":"子目录","dir":true},
                    {"fid":"file","file_name":"普通下载验收.txt","share_fid_token":"local-fixture-file-token","size":5},
                    {"fid":"slow","file_name":"慢速取消验收.txt","share_fid_token":"local-fixture-slow-token","size":5},
                    {"fid":"retry","file_name":"失败后重试验收.txt","share_fid_token":"local-fixture-retry-token","size":5}
                ])
            };
            return Json(json!({"status":200,"code":0,"metadata":{"_total":rows.as_array().unwrap().len()},"data":{"list":rows}})).into_response();
        }
        "/market/file/sort" => {
            json!({"list":[{"fid":"owned-folder","file_name":"CrayonShinChan","dir":true}]})
        }
        "/market/file" => json!({"fid":"owned-folder"}),
        "/market/share/sharepage/save" => {
            let file = input["fid_list"][0].as_str().unwrap_or_default();
            if !matches!(file, "file" | "slow" | "retry" | "nested") {
                return StatusCode::BAD_REQUEST.into_response();
            }
            json!({"task_id":file})
        }
        "/market/task" => {
            let file = query
                .get("task_id")
                .map(|value| value.as_ref())
                .unwrap_or_default();
            if !matches!(file, "file" | "slow" | "retry" | "nested") {
                return StatusCode::BAD_REQUEST.into_response();
            }
            json!({"status":2,"save_as":{"save_as_top_fids":[format!("owned-{file}")]}})
        }
        "/market/file/download" => {
            let Some(file) = input["fids"][0]
                .as_str()
                .and_then(|value| value.strip_prefix("owned-"))
            else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if !matches!(file, "file" | "slow" | "retry" | "nested") {
                return StatusCode::BAD_REQUEST.into_response();
            }
            json!([{"download_url":format!("{}/market/download/{file}",fixture.base)}])
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(json!({"status":200,"code":0,"data":data})).into_response()
}

async fn appyqk_api(
    State(fixture): State<Fixture>,
    uri: Uri,
    Json(input): Json<Value>,
) -> Response {
    let card = json!({"vodId":"42","vodName":"Rust 多清晰度验收影片","coverImg":"","remark":"三条测试地址"});
    let data = match uri.path() {
        "/yqk/v2/api/home/header" => {
            json!({"channeList":[{"channelId":"1","channelName":"电影"}]})
        }
        "/yqk/v2/api/channel/topicListView" => json!({"topicList":[{"vodList":[card]}]}),
        "/yqk/v1/api/search/search" => json!({"items":[card]}),
        "/yqk/v2/api/vodInfo/index" => {
            json!({"vodName":card["vodName"],"areaName":"公开测试样本","year":"2026","coverImg":"","intro":"三条地址使用同一公共 HLS 样本，只验证地址切换、续播与暂停状态，不代表画质对比。","updateRemark":"2集","actorList":[],"playerList":[{"playerName":"多地址","totalEpCount":"2","epList":[{"epId":"ep1","epName":"第1集"},{"epId":"ep2","epName":"第2集"}]}]})
        }
        "/yqk/v2/api/vodInfo/epDetail" => {
            json!([
                {"canPlay":true,"vodResolution":"a","showName":"样本地址 A"},
                {"canPlay":true,"vodResolution":"b","showName":"样本地址 B"},
                {"canPlay":true,"vodResolution":"c","showName":"样本地址 B"}
            ])
        }
        "/yqk/v2/api/vodInfo/playUrl" => match input["vodResolution"].as_str() {
            Some(quality @ ("a" | "b" | "c")) => {
                json!({"playUrl":format!("{}/quality/{quality}",fixture.base)})
            }
            _ => return StatusCode::BAD_REQUEST.into_response(),
        },
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(json!({"data":data})).into_response()
}

async fn quality_media(
    State(fixture): State<Fixture>,
    Path(quality): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let index = match quality.as_str() {
        "a" => 0,
        "b" => 1,
        "c" => 2,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if headers.contains_key("cookie") || headers.contains_key("authorization") {
        return (
            StatusCode::BAD_REQUEST,
            "API credentials reached fixture media",
        )
            .into_response();
    }
    let result = async {
        let base = url::Url::parse(&fixture.media)?;
        let address = query.get("url").unwrap_or(&fixture.media);
        let destination = url::Url::parse(address)?;
        ensure!(
            destination.origin() == base.origin()
                && destination.username().is_empty()
                && destination.password().is_none()
                && destination.fragment().is_none(),
            "测试媒体必须来自指定公开样本的 origin"
        );
        let mut request = fixture.client.get(destination);
        if let Some(range) = headers.get("range") {
            request = request.header("Range", range);
        }
        let upstream = request.send().await?.error_for_status()?;
        fixture.stats.quality[index].fetch_add(1, Ordering::Relaxed);
        let playlist = upstream
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("mpegurl"))
            || url::Url::parse(address)?.path().ends_with(".m3u8");
        if playlist {
            let mut bytes = Vec::new();
            let mut stream = upstream.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                ensure!(bytes.len() + chunk.len() <= 1024 * 1024, "测试清单超过预算");
                bytes.extend_from_slice(&chunk);
            }
            let text = std::str::from_utf8(&bytes)?;
            ensure!(text.trim_start().starts_with("#EXTM3U"), "测试清单无效");
            return Ok::<_, anyhow::Error>(
                (
                    [("content-type", "application/vnd.apple.mpegurl")],
                    crayon_core::media::rewrite_playlist(
                        text,
                        address,
                        &format!("{}/quality/{quality}", fixture.base),
                    ),
                )
                    .into_response(),
            );
        }
        let mut response = axum::http::Response::builder().status(upstream.status());
        for key in [
            "content-type",
            "content-length",
            "content-range",
            "accept-ranges",
        ] {
            if let Some(value) = upstream.headers().get(key) {
                response = response.header(key, value);
            }
        }
        Ok(response.body(axum::body::Body::from_stream(upstream.bytes_stream()))?)
    }
    .await;
    result.unwrap_or_else(|_| {
        (StatusCode::BAD_GATEWAY, "Public sample transfer failed").into_response()
    })
}

async fn bili_api(State(fixture): State<Fixture>, uri: Uri, headers: HeaderMap) -> Response {
    let card = json!({"aid":42,"bvid":"BV1fixture","title":"Rust 双轨 DASH 验收影片","pic":"","duration":60});
    let flv_card = json!({"aid":43,"bvid":"BV1fixtureflv","title":"Rust 有序双段 FLV · Big Buck Bunny","pic":"","duration":(fixture.flv.duration_ms * 2).div_ceil(1000)});
    let query = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .collect::<HashMap<_, _>>();
    let is_flv = query
        .get("aid")
        .or_else(|| query.get("avid"))
        .is_some_and(|id| id == "43");
    let data = match uri.path() {
        "/bili/x/web-interface/nav" => json!({"isLogin":false}),
        "/bili/x/web-interface/popular" => json!({"list":[card,flv_card],"no_more":true}),
        "/bili/x/web-interface/search/type" => {
            json!({"result":[card,flv_card],"numPages":1,"numResults":2,"pagesize":20})
        }
        "/bili/x/web-interface/view" if is_flv => {
            json!({"aid":43,"bvid":"BV1fixtureflv","cid":200,"title":flv_card["title"],"pic":"","tname":"电影","desc":format!("真实 H.264/AAC 双段；同一完整预告片重复两次，无转码。每段 {} ms / {} 字节；总 {} ms。样本：{}。 (c) copyright 2008, Blender Foundation / www.bigbuckbunny.org；CC BY 3.0 https://creativecommons.org/licenses/by/3.0/；许可 https://peach.blender.org/about/ 。请观察跨段连续时钟、跨段前后 seek 与重试续播，禁止用合成进度替代解码。",fixture.flv.duration_ms,fixture.flv.bytes.len(),fixture.flv.duration_ms*2,flv::SOURCE),"duration":(fixture.flv.duration_ms*2).div_ceil(1000),"owner":{"name":"Blender Foundation · CC BY 3.0"},"pages":[{"cid":200,"part":"有序双段 FLV"}]})
        }
        "/bili/x/web-interface/view" => {
            json!({"aid":42,"bvid":"BV1fixture","cid":100,"title":"Rust 双轨 DASH 验收影片","pic":"","tname":"电影","desc":"本机 Rust Bili 协议夹具，媒体为 Shaka 官方公开 Angel One 样本。","duration":60,"owner":{"name":"公开测试样本"},"pages":[{"cid":100,"part":"双轨 DASH"}]})
        }
        "/bili/x/web-interface/archive/related" => json!([]),
        "/bili/x/player/playurl" if is_flv => {
            if let Err(error) = fixture.stats.record_flv_resolution() {
                return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
            }
            // Reverse the wire order so the Rust Bili adapter must honor `order`.
            json!({"quality":32,"accept_quality":[32],"accept_description":["真实双段 FLV"],"format":"flv","timelength":fixture.flv.duration_ms*2,"durl":[
                {"order":2,"length":fixture.flv.duration_ms,"size":fixture.flv.bytes.len(),"url":format!("{}/bili/media/flv/2.flv",fixture.base)},
                {"order":1,"length":fixture.flv.duration_ms,"size":fixture.flv.bytes.len(),"url":format!("{}/bili/media/flv/1.flv",fixture.base)}
            ]})
        }
        "/bili/x/player/playurl" => {
            json!({"quality":32,"accept_quality":[32],"accept_description":["360P"],"dash":{"duration":60,"minBufferTime":2,"video":[{"id":32,"baseUrl":format!("{}/bili/media/video",fixture.base),"bandwidth":991296,"mimeType":"video/mp4","codecs":"avc1.4d4015","width":450,"height":360,"frameRate":"25","SegmentBase":{"indexRange":"862-1073","Initialization":"0-861"}}],"audio":[{"id":30280,"baseUrl":format!("{}/bili/media/audio",fixture.base),"bandwidth":130803,"mimeType":"audio/mp4","codecs":"mp4a.40.2","SegmentBase":{"indexRange":"786-1009","Initialization":"0-785"}}]}})
        }
        "/bili/media/video" | "/bili/media/audio" => {
            if headers.contains_key("cookie") || headers.contains_key("authorization") {
                return (
                    StatusCode::BAD_REQUEST,
                    "API credentials reached fixture media",
                )
                    .into_response();
            }
            let (file, counter) = if uri.path().ends_with("video") {
                ("video_360p_400k_h264.mp4", &fixture.stats.dash_video)
            } else {
                ("audio_en_2c_128k_aac.mp4", &fixture.stats.dash_audio)
            };
            // Fixed public sample tracks and byte ranges come from Shaka's official MPD.
            // https://storage.googleapis.com/shaka-demo-assets/angel-one/dash.mpd
            let response = async {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(25))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?;
                let mut request = client.get(format!(
                    "https://storage.googleapis.com/shaka-demo-assets/angel-one/{file}"
                ));
                if let Some(range) = headers.get("range") {
                    request = request.header("Range", range);
                }
                let upstream = request.send().await?;
                let mut response = axum::http::Response::builder().status(upstream.status());
                for key in [
                    "content-type",
                    "content-length",
                    "content-range",
                    "accept-ranges",
                ] {
                    if let Some(value) = upstream.headers().get(key) {
                        response = response.header(key, value);
                    }
                }
                counter.fetch_add(1, Ordering::Relaxed);
                Ok::<_, anyhow::Error>(
                    response.body(axum::body::Body::from_stream(upstream.bytes_stream()))?,
                )
            }
            .await;
            return response.unwrap_or_else(|error| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("Public sample transfer failed: {error}"),
                )
                    .into_response()
            });
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(json!({"code":0,"data":data})).into_response()
}

async fn flv_media(
    State(fixture): State<Fixture>,
    Path(segment): Path<String>,
    headers: HeaderMap,
) -> Response {
    let index = match segment.as_str() {
        "1.flv" => 0,
        "2.flv" => 1,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if headers.contains_key("cookie") || headers.contains_key("authorization") {
        return (
            StatusCode::BAD_REQUEST,
            "API credentials reached fixture media",
        )
            .into_response();
    }
    let bytes = &fixture.flv.bytes;
    let range = match headers.get("range").map(|value| value.to_str()).transpose() {
        Ok(value) => value,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let (status, start, end) = match flv::byte_range(range, bytes.len()) {
        Ok(Some((start, end))) => (StatusCode::PARTIAL_CONTENT, start, end),
        Ok(None) => (StatusCode::OK, 0, bytes.len() - 1),
        Err(_) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [("Content-Range", format!("bytes */{}", bytes.len()))],
            )
                .into_response();
        }
    };
    fixture.stats.flv_segments[index].fetch_add(1, Ordering::Relaxed);
    let mut response = Response::builder()
        .status(status)
        .header("Content-Type", "video/x-flv")
        .header("Accept-Ranges", "bytes")
        .header("Content-Length", end - start + 1)
        .header("Cache-Control", "no-store");
    if status == StatusCode::PARTIAL_CONTENT {
        response = response.header(
            "Content-Range",
            format!("bytes {start}-{end}/{}", bytes.len()),
        );
    }
    response.body(Body::from(bytes.slice(start..=end))).unwrap()
}

async fn subtitle_home() -> &'static str {
    "<ul class='navlist'><li><a href='/cz/movie_bt_series'>字幕分类</a></li></ul><div class='mi_ne_kd'><ul><li><a href='/cz/movie/42.html'><img alt='Rust 字幕验收影片' data-original='/poster.png'></a><div class='hdinfo'><span>本机协议夹具</span></div></li></ul></div>"
}

async fn subtitle_detail() -> &'static str {
    "<div class='moviedteail_tt'><h1>Rust 字幕验收影片</h1></div><div class='yp_context'>经 Rust 原生 Czsapp 协议与本地加密字幕验证播放链路。</div><div class='paly_list_btn'><a href='/cz/v_play/a.html'>字幕验收</a></div>"
}

const FIXTURE_KEY: &[u8; 16] = b"1234567890abcdef";
const FIXTURE_IV: &[u8; 16] = b"1234567890123456";

fn encrypted(bytes: &[u8], iv: &[u8]) -> Vec<u8> {
    cbc::Encryptor::<aes::Aes128>::new_from_slices(FIXTURE_KEY, iv)
        .expect("fixed fixture AES lengths")
        .encrypt_padded_vec_mut::<Pkcs7>(bytes)
}

async fn subtitle_player(State(fixture): State<Fixture>) -> String {
    let payload = format!(
        "video: {{url: {}}}, subtitle: {{url: \"/cz/subtitle.vtt\"}}",
        json!(fixture.media)
    );
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(encrypted(payload.as_bytes(), FIXTURE_IV));
    format!(
        "<script>var encrypted=\"{encoded}\";var x=function dncry(){{md5.enc.Utf8.parse(\"1234567890abcdef\");md5.enc.Utf8.parse(1234567890123456);}}</script>"
    )
}

async fn subtitle_packet() -> Vec<u8> {
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all("WEBVTT\n\n00:00:00.000 --> 00:10:00.000\nRust 原生字幕已显示\n".as_bytes())
        .expect("in-memory fixture gzip write");
    let mut packet = FIXTURE_KEY.to_vec();
    packet.extend(encrypted(
        &gzip.finish().expect("in-memory fixture gzip finish"),
        FIXTURE_KEY,
    ));
    packet
}

async fn danmaku_search() -> Json<Value> {
    Json(
        json!({"success":true,"animes":[{"animeId":"rust","animeTitle":"Rust 弹幕验收作品","episodeCount":1}]}),
    )
}

async fn danmaku_episodes() -> Json<Value> {
    Json(
        json!({"success":true,"bangumi":{"episodes":[{"episodeId":"rust-1","episodeTitle":"Rust 三种弹幕模式"}]}}),
    )
}

async fn danmaku_comments(State(fixture): State<Fixture>) -> Json<Value> {
    fixture.stats.comments.fetch_add(1, Ordering::Relaxed);
    let comments: Vec<_> = (0..120)
        .flat_map(|i| {
            [
                json!({"time":f64::from(i)*5.0,"mode":0,"color":"#FFFFFF","text":"Rust 滚动弹幕"}),
                json!({"time":f64::from(i)*5.0,"mode":1,"color":"#FFFF00","text":"Rust 顶部弹幕"}),
                json!({"time":f64::from(i)*5.0,"mode":2,"color":"#00FFFF","text":"Rust 底部弹幕"}),
            ]
        })
        .collect();
    Json(json!({"success":true,"comments":comments}))
}

async fn ai_summary(State(fixture): State<Fixture>, Json(input): Json<Value>) -> Json<Value> {
    let frames = input["messages"][1]["content"]
        .as_array()
        .map_or(0, |blocks| {
            blocks
                .iter()
                .filter(|block| block["type"] == "image_url")
                .count()
        });
    if frames == 0 {
        fixture.stats.ai_text.fetch_add(1, Ordering::Relaxed);
    } else {
        fixture.stats.ai_visual.fetch_add(1, Ordering::Relaxed);
        fixture.stats.frames.store(frames, Ordering::Relaxed);
    }
    Json(
        json!({"choices":[{"message":{"content":format!("Rust 本地验收服务已收到请求，图像数量：{frames}。此响应只验证请求链路，不代表 AI 真实识别结果。")}}]}),
    )
}

async fn self_check(sources: Arc<Sources>, stats: Arc<Stats>, flv: Arc<flv::Sample>) -> Result<()> {
    let sites = sources.sites()?;
    ensure!(sites.len() == 6, "验收配置的站点数量不符");
    let site = sites
        .iter()
        .find(|site| s(site, "spiderClass").ends_with(".Czsapp"))
        .context("原生字幕源未被识别")?;
    ensure!(
        site["enabled"] == true && site["unsupported"].is_null(),
        "原生字幕源未启用"
    );
    let key = s(site, "key");
    let catalogue = Arc::new(Catalogue::new(sources));
    let categories = catalogue.categories().await?;
    ensure!(!categories.is_empty(), "桌面验收夹具没有可浏览的分类");
    let category = s(&categories[0], "name");
    let page = catalogue.browse(&category, "", 1).await?;
    ensure!(
        page["results"]
            .as_array()
            .is_some_and(|results| results.iter().any(|result| {
                result["ok"] == true
                    && result["list"]
                        .as_array()
                        .is_some_and(|items| !items.is_empty())
            })),
        "桌面验收分类未返回影片"
    );
    let media = Arc::new(Media::new(catalogue.clone())?);
    let dash = media
        .resolve(
            &crayon_core::spider::make_url("rust-dash", "B站", "42+100+32+360P"),
            &json!({"siteKey":"rust-dash"}),
            &CancellationToken::new(),
        )
        .await?;
    ensure!(
        dash["ok"] == true && s(&dash, "url").starts_with("https://crayon-inline.invalid/dash/"),
        "Rust Bili 未生成有效内存 DASH 计划"
    );
    let result = media
        .resolve(
            &crayon_core::spider::make_url("rust-dash", "B站", "43+200+32+真实双段FLV"),
            &json!({"siteKey":"rust-dash"}),
            &CancellationToken::new(),
        )
        .await?;
    let raw = s(&result, "url");
    let proxy = media.start_proxy().await?;
    let plan = media
        .flv_source(&raw, &proxy, "desktop-fixture-check")?
        .context("真实 FLV 未返回分段计划")?;
    ensure!(
        plan["duration"] == flv.duration_ms * 2
            && plan["segments"]
                .as_array()
                .is_some_and(|segments| segments.len() == 2),
        "真实 FLV 总时长或段数无效"
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    for index in 0..2 {
        let segment = &plan["segments"][index];
        ensure!(
            segment["duration"] == flv.duration_ms && segment["filesize"] == flv.bytes.len(),
            "FLV 分段元数据未保留实际时长和字节数"
        );
        let response = client
            .get(s(segment, "url"))
            .header("Range", "bytes=0-12")
            .send()
            .await?;
        ensure!(
            response.status() == StatusCode::PARTIAL_CONTENT,
            "FLV 分段 Range 未保留 206"
        );
        ensure!(
            response.bytes().await? == flv.bytes.slice(..13),
            "FLV 分段未返回真实文件头"
        );
        ensure!(
            stats.flv_segments[index].load(Ordering::Relaxed) == 1,
            "FLV order 未恢复有序分段"
        );
    }
    media.release_flv(&raw)?;
    println!("[PASS] 真实双段 FLV 结构、排序、精确时长/字节与 Range 通过；未验证 MSE 解码与 seek");
    let result = media
        .resolve(
            &crayon_core::spider::make_url(&key, "", "a"),
            &json!({"siteKey":key}),
            &CancellationToken::new(),
        )
        .await?;
    ensure!(result["ok"] == true, "原生字幕源未返回媒体结果");
    ensure!(
        crayon_core::subtitle::SubtitleTrack::from_result(&result)?.is_some(),
        "原生字幕未通过播放计划校验"
    );
    let detail = catalogue.detail("rust-quality", "42").await?;
    let episode = &detail["lines"][0]["episodes"][0];
    let result = media
        .resolve(
            &s(episode, "url"),
            &json!({"siteKey":"rust-quality"}),
            &CancellationToken::new(),
        )
        .await?;
    let variants = result["urls"].as_array().context("多清晰度地址未保留")?;
    ensure!(
        result["ok"] == true
            && variants.len() == 3
            && variants[0]["name"] == "样本地址 A"
            && variants[1]["name"] == "样本地址 B"
            && variants[2]["name"] == "样本地址 B"
            && variants[0]["url"] != variants[1]["url"]
            && result["sourceDanmaku"]["kind"] == "match",
        "多清晰度或来源弹幕播放计划不完整"
    );
    let cancel = CancellationToken::new();
    let account_site = sites
        .iter()
        .find(|site| site["key"] == "rust-accounts")
        .context("账号验收源未被添加")?;
    let intent = catalogue
        .spider
        .call(
            account_site,
            "action",
            json!({"action":"addQuark"}),
            10.0,
            &cancel,
        )
        .await?;
    ensure!(
        intent["uiAction"]["kind"] == "authorizeAccount"
            && intent["uiAction"]["provider"] == "quark",
        "Config 未返回 Rust 账号授权入口"
    );
    let market_site = sites
        .iter()
        .find(|site| site["key"] == "rust-market")
        .context("PanMarket 验收源未被添加")?;
    let recommendations = catalogue
        .spider
        .call(
            market_site,
            "category",
            json!({"tid":"recommend","pg":"1","extend":{}}),
            10.0,
            &cancel,
        )
        .await?;
    let directory = s(&recommendations["list"][0], "vod_id");
    ensure!(
        directory.starts_with("dir|quark|"),
        "PanMarket 未返回本地分享目录入口"
    );
    let params = json!({"tid":directory,"pg":"1","extend":{}});
    ensure!(
        catalogue
            .spider
            .call(market_site, "category", params.clone(), 10.0, &cancel)
            .await
            .is_err(),
        "目录夹具的首次失败未触发"
    );
    let listing = catalogue
        .spider
        .call(market_site, "category", params, 10.0, &cancel)
        .await?;
    let files = listing["list"]
        .as_array()
        .context("PanMarket 目录结果无效")?;
    ensure!(files.len() == 4, "PanMarket 本地验收文件不完整");
    let file = files
        .iter()
        .find(|row| row["vod_name"] == "普通下载验收.txt")
        .context("普通下载验收文件未列出")?;
    let detail = catalogue
        .spider
        .call(
            market_site,
            "detail",
            json!({"ids":[file["vod_id"]]}),
            10.0,
            &cancel,
        )
        .await?;
    ensure!(
        detail["list"][0]["vod_name"] == "普通下载验收.txt"
            && stats.market_downloads.load(Ordering::Relaxed) == 0,
        "读取文件详情不应开始下载"
    );
    Ok(())
}

#[cfg(windows)]
mod playback_process {
    use super::*;
    use std::{
        ffi::c_void,
        mem::size_of,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        path::Path,
        process::{Child, ExitStatus},
        ptr,
        time::Instant,
    };
    type Handle = *mut c_void;

    // Layout and constants mirror Windows SDK JOBOBJECT_* and IO_COUNTERS.
    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        process_time: i64,
        job_time: i64,
        flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_limit: u32,
        affinity: usize,
        priority: u32,
        scheduling: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Accounting {
        user_time: i64,
        kernel_time: i64,
        period_user_time: i64,
        period_kernel_time: i64,
        page_faults: u32,
        total_processes: u32,
        active_processes: u32,
        terminated_processes: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(job: Handle, class: i32, data: *const c_void, size: u32) -> i32;
        fn QueryInformationJobObject(
            job: Handle,
            class: i32,
            data: *mut c_void,
            size: u32,
            length: *mut u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn CreateEventW(
            attributes: *const c_void,
            manual: i32,
            initial: i32,
            name: *const u16,
        ) -> Handle;
        fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> Handle;
        fn SetEvent(event: Handle) -> i32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        fn GetLastError() -> u32;
    }
    fn owned(handle: Handle, context: &str) -> Result<OwnedHandle> {
        if handle.is_null() {
            return Err(std::io::Error::last_os_error()).context(context.to_owned());
        }
        // These API results are exclusively owned, non-inheritable kernel handles.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
    fn gate_name(nonce: &str) -> Result<Vec<u16>> {
        let nonce = uuid::Uuid::parse_str(nonce).context("验收进程闸门 nonce 无效")?;
        Ok(format!("Local\\crayon-playback-check-{nonce}")
            .encode_utf16()
            .chain(Some(0))
            .collect())
    }
    pub(super) fn wait_for_parent(nonce: &str) -> Result<()> {
        let name = gate_name(nonce)?;
        let event = owned(
            unsafe { OpenEventW(0x0010_0000, 0, name.as_ptr()) },
            "无法打开验收父进程闸门",
        )?;
        // This is the child main's first operation, before Services, Tokio, or WebView2.
        let status = unsafe { WaitForSingleObject(event.as_raw_handle(), 15_000) };
        if status == u32::MAX {
            return Err(std::io::Error::last_os_error()).context("验收父进程闸门等待失败");
        }
        ensure!(status == 0, "父进程没有在 15 秒内纳管验收进程");
        Ok(())
    }
    pub(super) struct PlaybackChild {
        process: Child,
        job: OwnedHandle,
        _gate: OwnedHandle,
        assigned: bool,
        reaped: bool,
        cleaned: bool,
    }
    impl PlaybackChild {
        pub(super) fn spawn(directory: &Path, report: &Path, nonce: &str) -> Result<Self> {
            let job = owned(
                unsafe { CreateJobObjectW(ptr::null(), ptr::null()) },
                "无法创建验收进程 Job Object",
            )?;
            let mut limits = ExtendedLimits::default();
            // Descendants cannot break away; closing this parent-owned job also kills WebView2.
            limits.basic.flags = 0x2000;
            ensure!(
                unsafe {
                    SetInformationJobObject(
                        job.as_raw_handle(),
                        9,
                        (&limits as *const ExtendedLimits).cast(),
                        size_of::<ExtendedLimits>() as u32,
                    )
                } != 0,
                "无法设置验收 Job 退出清理：{}",
                std::io::Error::last_os_error()
            );
            let name = gate_name(nonce)?;
            let raw_gate = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
            let gate_error = unsafe { GetLastError() };
            let gate = owned(raw_gate, "无法创建验收进程闸门")?;
            ensure!(gate_error != 183, "验收 nonce 闸门已被占用");
            let process = std::process::Command::new(std::env::current_exe()?)
                .arg("--playback-check-child")
                .arg(directory)
                .arg(report)
                .arg(nonce)
                .env("CRAYON_DISABLE_BUNDLED_SOURCES", "1")
                .current_dir(directory)
                .spawn()
                .context("无法启动 Rust WebView2 验收子进程")?;
            let mut child = Self {
                process,
                job,
                _gate: gate,
                assigned: false,
                reaped: false,
                cleaned: false,
            };
            ensure!(
                unsafe {
                    AssignProcessToJobObject(
                        child.job.as_raw_handle(),
                        child.process.as_raw_handle(),
                    )
                } != 0,
                "无法将验收进程加入 Job：{}",
                std::io::Error::last_os_error()
            );
            child.assigned = true;
            // Release only after assignment; the child cannot create a WebView2 tree beforehand.
            ensure!(
                unsafe { SetEvent(child._gate.as_raw_handle()) } != 0,
                "无法放行验收子进程：{}",
                std::io::Error::last_os_error()
            );
            Ok(child)
        }
        pub(super) fn wait_for_exit(&mut self) -> Result<ExitStatus> {
            let deadline = Instant::now() + Duration::from_secs(120);
            loop {
                if let Some(status) = self.process.try_wait()? {
                    self.reaped = true;
                    return Ok(status);
                }
                ensure!(Instant::now() < deadline, "真实 WebView2 验收超过 120 秒");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        pub(super) fn cleanup(&mut self) -> Result<()> {
            if self.cleaned {
                return Ok(());
            }
            if self.assigned {
                ensure!(
                    unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) } != 0,
                    "终止验收进程树失败：{}",
                    std::io::Error::last_os_error()
                );
            } else if !self.reaped
                && let Err(error) = self.process.kill()
            {
                self.reaped = self.process.try_wait()?.is_some();
                ensure!(self.reaped, "终止尚未入 Job 的验收子进程失败：{error}");
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if !self.reaped {
                    self.reaped = self.process.try_wait()?.is_some();
                }
                let mut accounting = Accounting::default();
                ensure!(
                    unsafe {
                        QueryInformationJobObject(
                            self.job.as_raw_handle(),
                            1,
                            (&mut accounting as *mut Accounting).cast(),
                            size_of::<Accounting>() as u32,
                            ptr::null_mut(),
                        )
                    } != 0,
                    "无法核验验收 Job 清理状态：{}",
                    std::io::Error::last_os_error()
                );
                if self.reaped && accounting.active_processes == 0 {
                    self.cleaned = true;
                    return Ok(());
                }
                ensure!(
                    Instant::now() < deadline,
                    "验收子进程树在 5 秒内未全部退出，Job 活动进程 {}",
                    accounting.active_processes
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    impl Drop for PlaybackChild {
        fn drop(&mut self) {
            if let Err(error) = self.cleanup() {
                eprintln!("[FAIL] 验收进程树清理：{error:#}");
            }
        }
    }
}
#[cfg(not(windows))]
mod playback_process {
    pub(super) fn wait_for_parent(_nonce: &str) -> anyhow::Result<()> {
        anyhow::bail!("真实 WebView2 验收仅支持 Windows")
    }
}

#[cfg(windows)]
fn playback_check(directory: &std::path::Path, stats: &Stats, duration_ms: u32) -> Result<()> {
    ensure!(
        duration_ms == 33_042,
        "真实 FLV 样本时长已改变，不能沿用 33042ms 边界验收"
    );
    let nonce = uuid::Uuid::new_v4().to_string();
    let report = directory.join("playback-check.json");
    let resolves = stats.flv_resolves.load(Ordering::Relaxed);
    let first = stats.flv_segments[0].load(Ordering::Relaxed);
    let second = stats.flv_segments[1].load(Ordering::Relaxed);
    let dash_video = stats.dash_video.load(Ordering::Relaxed);
    let dash_audio = stats.dash_audio.load(Ordering::Relaxed);
    let mut child = playback_process::PlaybackChild::spawn(directory, &report, &nonce)?;
    let outcome = child.wait_for_exit();
    let cleanup = child.cleanup();
    let status = match (outcome, cleanup) {
        (Ok(status), Ok(())) => status,
        (Err(error), Ok(())) | (Ok(_), Err(error)) => return Err(error),
        (Err(error), Err(cleanup)) => {
            return Err(error.context(format!("验收进程树清理也失败：{cleanup:#}")));
        }
    };
    ensure!(
        status.success(),
        "真实 WebView2 验收子进程异常退出：{status}"
    );
    let metadata = std::fs::symlink_metadata(&report).context("子进程没有产生结构化播放证据")?;
    ensure!(
        metadata.file_type().is_file() && metadata.len() <= 512 * 1024,
        "桌面播放报告类型或大小无效"
    );
    let evidence: Value = serde_json::from_slice(&std::fs::read(&report)?)?;
    crayon_core::ui::playback_check::validate_report(&evidence, &nonce)?;
    ensure!(
        stats.flv_resolves.load(Ordering::Relaxed) >= resolves + 2
            && stats.flv_segments[0].load(Ordering::Relaxed) >= first + 2
            && stats.flv_segments[1].load(Ordering::Relaxed) > second,
        "真实播放没有经本地 Bili 重新解析、重取第一段并请求第二段"
    );
    stats.verify_flv_remount_request()?;
    ensure!(
        stats.dash_video.load(Ordering::Relaxed) > dash_video
            && stats.dash_audio.load(Ordering::Relaxed) > dash_audio,
        "真实DASH控件验收没有同时请求音视频媒体"
    );
    for stage in evidence["stages"].as_array().context("播放证据缺少阶段")? {
        let samples = stage["samples"].as_array().context("阶段快照缺失")?;
        let first = samples.first().context("阶段快照为空")?;
        let last = samples.last().context("阶段快照为空")?;
        println!(
            "[PASS] WebView2 {}：clock {} → {}s，总帧 {} → {}，累计丢帧 {} → {}",
            s(stage, "name"),
            first["snapshot"]["position"],
            last["snapshot"]["position"],
            first["snapshot"]["totalVideoFrames"],
            last["snapshot"]["totalVideoFrames"],
            first["snapshot"]["droppedVideoFrames"],
            last["snapshot"]["droppedVideoFrames"]
        );
    }
    println!(
        "[PASS] WebView2 Rust控件：超分 off/auto 回执及持久化、DASH音轨快照 {} → {}、旧revision拒绝、音视频请求及视频帧推进",
        evidence["controls"]["tracksBefore"]["revision"],
        evidence["controls"]["tracksAfter"]["revision"]
    );
    Ok(())
}

#[cfg(test)]
mod playback_stats_tests {
    use super::*;

    #[test]
    fn old_first_segment_requests_cannot_satisfy_remount_request() {
        let stats = Stats::default();
        stats.record_flv_resolution().unwrap();
        stats.flv_segments[0].store(4, Ordering::Release);
        stats.record_flv_resolution().unwrap();
        assert!(stats.verify_flv_remount_request().is_err());
        stats.flv_segments[0].fetch_add(1, Ordering::AcqRel);
        stats.verify_flv_remount_request().unwrap();
    }

    #[test]
    fn missing_second_plan_is_distinct_from_zero_request_baseline() {
        let stats = Stats::default();
        stats.record_flv_resolution().unwrap();
        stats.flv_segments[0].store(2, Ordering::Release);
        assert!(stats.verify_flv_remount_request().is_err());
        let stats = Stats::default();
        stats.record_flv_resolution().unwrap();
        stats.record_flv_resolution().unwrap();
        assert!(stats.verify_flv_remount_request().is_err());
        stats.flv_segments[0].store(1, Ordering::Release);
        stats.verify_flv_remount_request().unwrap();
    }
}
#[cfg(not(windows))]
fn playback_check(_directory: &std::path::Path, _stats: &Stats, _duration_ms: u32) -> Result<()> {
    anyhow::bail!("真实 WebView2 验收仅支持 Windows")
}

fn main() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if args
        .first()
        .is_some_and(|arg| arg == "--playback-check-child")
    {
        ensure!(args.len() == 4, "验收子进程参数数量无效");
        let nonce = args[3].to_str().context("验收 nonce 不是 UTF-8")?;
        playback_process::wait_for_parent(nonce)?;
        return crayon_core::ui::playback_check::launch(
            std::path::Path::new(&args[1]),
            std::path::Path::new(&args[2]),
            nonce,
        );
    }
    let playback_check_only = args.iter().any(|arg| arg == "--playback-check");
    let self_check_only = args.iter().any(|arg| arg == "--self-check");
    ensure!(
        !(playback_check_only && self_check_only),
        "--playback-check 与 --self-check 不能同时使用"
    );
    let media = std::env::var("CRAYON_SMOKE_MEDIA")
        .unwrap_or_else(|_| "https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8".into());
    ensure!(
        crayon_core::http::is_http_url(&media),
        "CRAYON_SMOKE_MEDIA 必须是 HTTP/HTTPS 测试媒体"
    );
    let executable = std::env::current_exe()?
        .parent()
        .and_then(|p| p.parent())
        .context("无法定位 Cargo 输出目录")?
        .join(if cfg!(windows) {
            "crayon-rust.exe"
        } else {
            "crayon-rust"
        });
    ensure!(
        playback_check_only || executable.is_file(),
        "请先 cargo build --locked --bin crayon-rust"
    );
    let temporary = tempfile::Builder::new()
        .prefix("crayon-native-desktop-")
        .tempdir()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let cancel = CancellationToken::new();
    let server_cancel = cancel.clone();
    let (listener, base) = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        Ok::<_, anyhow::Error>((listener, base))
    })?;
    let stats = Arc::new(Stats::default());
    let flv = Arc::new(runtime.block_on(flv::Sample::download(temporary.path()))?);
    println!("[INFO] FLV 来源：{}", flv::SOURCE);
    println!(
        "[INFO] FLV 实测：{} 字节，每段 {} ms，重复两段共 {} ms，AVC帧 {}，AAC帧 {}，IDR关键帧 {}，SHA256 {}",
        flv.bytes.len(),
        flv.duration_ms,
        flv.duration_ms * 2,
        flv.video_frames,
        flv.audio_frames,
        flv.keyframes,
        flv.sha256
    );
    println!(
        "[INFO] FLV 轨道末尾：video {} ms，audio {} ms；整段时长取 metadata 并对照最长轨道。",
        flv.video_end_ms, flv.audio_end_ms
    );
    println!(
        "[INFO] (c) copyright 2008, Blender Foundation / www.bigbuckbunny.org；CC BY 3.0 https://creativecommons.org/licenses/by/3.0/；完整预告片重复两次，无转码。"
    );
    let app = Router::new()
        .route("/config", get(config))
        .route("/api", get(catalogue))
        .route("/live.txt", get(live))
        .route("/cz/", get(subtitle_home))
        .route("/cz/movie/42.html", get(subtitle_detail))
        .route("/cz/v_play/a.html", get(subtitle_player))
        .route("/cz/subtitle.vtt", get(subtitle_packet))
        .route("/cz/xssearch", get(subtitle_home))
        .route("/api/v2/search/anime", get(danmaku_search))
        .route("/api/v2/bangumi/rust", get(danmaku_episodes))
        .route("/api/v2/comment/rust-1", get(danmaku_comments))
        .route("/chat/completions", post(ai_summary))
        .route("/bili/{*endpoint}", get(bili_api))
        .route("/bili/media/flv/{segment}", get(flv_media))
        .route("/yqk/{*endpoint}", post(appyqk_api))
        .route("/quality/{quality}", get(quality_media))
        .route("/market/{*endpoint}", any(market_api))
        .layer(DefaultBodyLimit::max(32_000_000))
        .with_state(Fixture {
            base: base.clone(),
            media,
            flv: flv.clone(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(25))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            stats: stats.clone(),
            shutdown: cancel.clone(),
        });
    let server = runtime.spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(server_cancel.cancelled_owned())
            .await
    });
    let store = Arc::new(Store::open(temporary.path())?);
    store.allow_loopback_account_origin(&base)?;
    Accounts::new(store.clone())
        .set_primary(Provider::Quark, "__pus=local-desktop-fixture-only")?;
    store.save_settings(
        &json!({"ai":{"apiKey":"local-fixture-only","model":"rust-fixture","baseUrl":base},
        "danmaku":{"enabled":true,"baseUrl":base}}),
    )?;
    let sources = Arc::new(Sources::new(store)?);
    let source =
        sources.add(&json!({"name":"Rust 本地桌面验收","url":format!("{base}/config")}))?;
    runtime.block_on(sources.sync(source["id"].as_str().context("本地配置缺少 ID")?))?;
    println!("[INFO] 独立临时数据与 Rust 本地目录已就绪；关闭验收窗口后自动回收。");
    println!(
        "[INFO] Config 可进入账号设置；PanMarket 首次读目录失败后可原地重试。普通文件可完成，慢速文件可取消，失败文件会在一次下载失败后供显式重试。"
    );
    let status = if self_check_only {
        runtime.block_on(self_check(sources.clone(), stats.clone(), flv.clone()))
    } else if playback_check_only {
        playback_check(temporary.path(), &stats, flv.duration_ms)
    } else {
        let isolated_executable = temporary
            .path()
            .join(executable.file_name().context("桌面程序没有文件名")?);
        std::fs::copy(&executable, &isolated_executable).context("无法隔离桌面验收程序")?;
        if let Some(directory) = executable.parent() {
            let loader = directory.join("WebView2Loader.dll");
            if loader.is_file() {
                std::fs::copy(&loader, temporary.path().join("WebView2Loader.dll"))
                    .context("无法隔离 WebView2 加载器")?;
            }
        }
        std::process::Command::new(isolated_executable)
            .env("CRAYON_DISABLE_BUNDLED_SOURCES", "1")
            .arg("--data-dir")
            .arg(temporary.path())
            .status()
            .context("无法启动 Rust 桌面程序")
            .and_then(|status| {
                ensure!(status.success(), "桌面验收进程异常退出");
                Ok(())
            })
    };
    cancel.cancel();
    runtime.block_on(async { tokio::time::timeout(Duration::from_secs(3), server).await })???;
    drop(sources);
    drop(runtime);
    let directory: PathBuf = temporary.keep();
    let mut cleanup = std::fs::remove_dir_all(&directory);
    for _ in 0..5 {
        if cleanup.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(400));
        cleanup = std::fs::remove_dir_all(&directory);
    }
    cleanup.with_context(|| format!("临时验收目录仍被占用：{}", directory.display()))?;
    status?;
    println!(
        "[INFO] 本地桩请求：AI资料 {}，AI图像 {}，最近图像数 {}，弹幕加载 {}",
        stats.ai_text.load(Ordering::Relaxed),
        stats.ai_visual.load(Ordering::Relaxed),
        stats.frames.load(Ordering::Relaxed),
        stats.comments.load(Ordering::Relaxed)
    );
    println!(
        "[INFO] 双轨 DASH 媒体请求：video {}，audio {}",
        stats.dash_video.load(Ordering::Relaxed),
        stats.dash_audio.load(Ordering::Relaxed)
    );
    println!(
        "[INFO] 双段 FLV 请求：解析 {}，第1段 {}，第2段 {}",
        stats.flv_resolves.load(Ordering::Relaxed),
        stats.flv_segments[0].load(Ordering::Relaxed),
        stats.flv_segments[1].load(Ordering::Relaxed)
    );
    println!(
        "[INFO] 多地址公共样本请求：A {}，B {}，B(2) {}",
        stats.quality[0].load(Ordering::Relaxed),
        stats.quality[1].load(Ordering::Relaxed),
        stats.quality[2].load(Ordering::Relaxed)
    );
    println!(
        "[INFO] 网盘本地桩请求：目录 {}，下载 {}，失败重试文件传输 {}",
        stats.market_listings.load(Ordering::Relaxed),
        stats.market_downloads.load(Ordering::Relaxed),
        stats.market_retry_downloads.load(Ordering::Relaxed)
    );
    if playback_check_only {
        println!(
            "[PASS] 真实 WebView2 解码帧、跨33042ms段边界、回跳、暂停、销毁重挂与历史续播通过；子进程、Rust测试服务器及独立TEMP数据已回收"
        );
    } else if self_check_only {
        println!("[PASS] Rust 协议自检通过，测试服务器和独立临时数据已回收（未启动桌面窗口）");
    } else {
        println!(
            "[PASS] 验收进程正常退出，Rust 测试服务器和独立临时数据已回收（交互结果需另行核验）"
        );
    }
    Ok(())
}
