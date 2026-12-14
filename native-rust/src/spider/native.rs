mod ali;
mod alllive;
mod appdrama2;
mod appget;
mod appqi;
mod apprj;
mod appyqk;
mod baidu;
mod bdys;
mod bili;
mod config;
mod czsapp;
mod ddys;
mod dm84;
mod douban;
mod duopan;
mod firstaid;
mod guangya;
mod guazity;
mod gulu;
mod gulu_ticket;
mod gz360;
mod hxq;
mod ikanbot;
mod jianpian;
mod jianpian_legacy;
mod jpys;
mod kanqiu;
mod kuaikan;
mod kuba_cl;
mod kugou;
mod meiju_mi;
mod meiju_tt;
mod misou;
mod mp4mov;
mod new6v;
mod pan123;
mod panmarket;
mod pansearch;
mod push;
mod quark_uc;
mod saohuo;
mod seed_hub;
mod sp360;
mod subtitles;
mod xunlei8;
mod ygp;
mod yj1211;
pub(crate) use jianpian::JianpianReader;

use crate::{
    accounts::{Accounts, Provider},
    http::{DEFAULT_UA, header_map},
    model::{s, text},
};
use anyhow::{Context, Result, bail};
use futures_util::{StreamExt, future::BoxFuture};
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use url::Url;

const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_HTTP_REQUESTS: usize = 128;
const ACCOUNT_SCOPE_FIELD: &str = "_accountScope";
const ANONYMOUS_ALI_SCOPE: &str = "anonymous:ali";

#[derive(Clone)]
pub(crate) struct AccountScope {
    provider: Provider,
    scope: String,
}
impl AccountScope {
    pub(crate) fn new(provider: Provider, scope: String) -> Result<Self> {
        anyhow::ensure!(
            uuid::Uuid::parse_str(&scope).is_ok_and(|id| id.to_string() == scope),
            "本地账号标识格式无效"
        );
        Ok(Self { provider, scope })
    }
    pub(crate) fn from_playback(provider: Provider, scope: String) -> Result<Self> {
        if provider == Provider::Ali && scope == ANONYMOUS_ALI_SCOPE {
            return Ok(Self { provider, scope });
        }
        Self::new(provider, scope)
    }
    fn anonymous(&self) -> bool {
        self.provider == Provider::Ali && self.scope == ANONYMOUS_ALI_SCOPE
    }
    fn verify(&self, accounts: &Accounts) -> Result<()> {
        let matches = if self.anonymous() {
            accounts
                .credentials(self.provider)?
                .as_object()
                .is_some_and(serde_json::Map::is_empty)
        } else {
            accounts.matches_scope(self.provider, &self.scope)?
        };
        anyhow::ensure!(matches, "账号已清除或切换，旧请求已停止");
        Ok(())
    }
    pub(crate) fn with_scope<T>(
        &self,
        store: &Arc<crate::storage::Store>,
        operation: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if !self.anonymous() {
            return Accounts::new(store.clone()).with_scope(self.provider, &self.scope, operation);
        }
        // Anonymous publication shares the account write lock without creating a record.
        store.inspect("cloud-accounts", json!({}), |values| {
            let records = values.as_object().context("本地账号数据格式无效")?;
            anyhow::ensure!(
                records.get(self.provider.key()).is_none_or(|record| {
                    record.is_null() || record.as_object().is_some_and(serde_json::Map::is_empty)
                }),
                "账号已清除或切换，旧请求结果未保存"
            );
            operation()
        })
    }
}
pub(super) struct CallContext<'a> {
    pub store: &'a Arc<crate::storage::Store>,
    pub account: Option<AccountScope>,
}
fn account_scope_snapshot(store: &crate::storage::Store) -> Result<Value> {
    let values = store.read("cloud-accounts", json!({}))?;
    anyhow::ensure!(values.is_object(), "本地账号数据格式无效");
    Ok(Value::Object(
        Provider::ALL
            .into_iter()
            .map(|provider| {
                (
                    provider.key().into(),
                    values[provider.key()]["accountScope"].clone(),
                )
            })
            .collect(),
    ))
}
fn playback_provider(payload: &Value) -> Result<Option<Provider>> {
    if !payload["aliMedia"].is_null() {
        return Ok(Some(Provider::Ali));
    }
    if payload["nativeMedia"].is_null() {
        return Ok(None);
    }
    Ok(Some(match payload["nativeMedia"]["provider"].as_str() {
        Some("quark") => Provider::Quark,
        Some("uc") => Provider::Uc,
        Some("baidu") => Provider::Baidu,
        Some("guangya") => Provider::Guangya,
        Some("pan123") => Provider::Pan123,
        _ => bail!("原生媒体提供方无效"),
    }))
}

#[derive(Clone, Copy)]
enum Kind {
    Config,
    Ali,
    PanSearch,
    PanMarket,
    WangPan,
    Push,
    MiSou,
    Duopan,
    Alllive,
    AppDrama2,
    AppGet,
    AppQi,
    AppRJ,
    AppYQK,
    Bdys,
    Bili,
    Sp360,
    Ikanbot,
    Czsapp,
    Ddys,
    Dm84,
    Douban,
    Gz360,
    GuaziTY,
    Kanqiu,
    SaoHuo,
    Jpys,
    FirstAid,
    Ygp,
    Jianpian,
    JianPian,
    Kuaikan,
    Kugou,
    Gulu,
    Hxq,
    Xunlei8,
    Yj1211,
    SeedHub,
    KubaCL,
    Mp4Mov,
    New6v,
    MeijuTT,
    MeijuMi,
}
fn kind(site: &Value) -> Option<Kind> {
    match s(site, "spiderClass").as_str() {
        "com.github.catvod.spider.Config" => Some(Kind::Config),
        "com.github.catvod.spider.Ali" => Some(Kind::Ali),
        "com.github.catvod.spider.PanSearch" => Some(Kind::PanSearch),
        "com.github.catvod.spider.PanMarket" => Some(Kind::PanMarket),
        "com.github.catvod.spider.WangPan" => Some(Kind::WangPan),
        "com.github.catvod.spider.Push" => Some(Kind::Push),
        "com.github.catvod.spider.MiSou" => Some(Kind::MiSou),
        "com.github.catvod.spider.Duopan" => Some(Kind::Duopan),
        "com.github.catvod.spider.Alllive" => Some(Kind::Alllive),
        "com.github.catvod.spider.AppDrama2" => Some(Kind::AppDrama2),
        "com.github.catvod.spider.AppGet" => Some(Kind::AppGet),
        "com.github.catvod.spider.AppQi" => Some(Kind::AppQi),
        "com.github.catvod.spider.AppRJ" => Some(Kind::AppRJ),
        "com.github.catvod.spider.AppYQK" => Some(Kind::AppYQK),
        "com.github.catvod.spider.Bdys" => Some(Kind::Bdys),
        "com.github.catvod.spider.Bili" => Some(Kind::Bili),
        "com.github.catvod.spider.SP360" => Some(Kind::Sp360),
        "com.github.catvod.spider.Ikanbot" => Some(Kind::Ikanbot),
        "com.github.catvod.spider.Czsapp" => Some(Kind::Czsapp),
        "com.github.catvod.spider.Ddys" => Some(Kind::Ddys),
        "com.github.catvod.spider.Dm84" => Some(Kind::Dm84),
        "com.github.catvod.spider.Douban" => Some(Kind::Douban),
        "com.github.catvod.spider.Gz360" => Some(Kind::Gz360),
        "com.github.catvod.spider.GuaziTY" => Some(Kind::GuaziTY),
        "com.github.catvod.spider.Kanqiu" => Some(Kind::Kanqiu),
        "com.github.catvod.spider.SaoHuo" => Some(Kind::SaoHuo),
        "com.github.catvod.spider.Jpys" => Some(Kind::Jpys),
        "com.github.catvod.spider.FirstAid" => Some(Kind::FirstAid),
        "com.github.catvod.spider.YGP" => Some(Kind::Ygp),
        "com.github.catvod.spider.Jianpian" => Some(Kind::Jianpian),
        "com.github.catvod.spider.JianPian" => Some(Kind::JianPian),
        "com.github.catvod.spider.Kuaikan" => Some(Kind::Kuaikan),
        "com.github.catvod.spider.Kugou" => Some(Kind::Kugou),
        "com.github.catvod.spider.Gulu" => Some(Kind::Gulu),
        "com.github.catvod.spider.Hxq" => Some(Kind::Hxq),
        "com.github.catvod.spider.Xunlei8" => Some(Kind::Xunlei8),
        "com.github.catvod.spider.Yj1211" => Some(Kind::Yj1211),
        "com.github.catvod.spider.SeedHub" => Some(Kind::SeedHub),
        "com.github.catvod.spider.KubaCL" => Some(Kind::KubaCL),
        "com.github.catvod.spider.Mp4Mov" => Some(Kind::Mp4Mov),
        "com.github.catvod.spider.New6v" => Some(Kind::New6v),
        "com.github.catvod.spider.MeijuTT" => Some(Kind::MeijuTT),
        "com.github.catvod.spider.MeijuMi" => Some(Kind::MeijuMi),
        _ => None,
    }
}

pub fn native_supported(site: &Value) -> bool {
    kind(site).is_some()
}

pub(crate) fn transform_hxq_hls(input: &str, source: &str, cdn_base: &str) -> Result<String> {
    hxq::transform_hls(input, source, cdn_base)
}

pub fn native_manifest(site: &Value) -> Option<Value> {
    let (id, domains, capabilities) = match kind(site)? {
        Kind::Config => (
            "config",
            vec![],
            vec![
                "init", "home", "category", "detail", "search", "player", "action", "destroy",
            ],
        ),
        Kind::PanMarket => (
            "panmarket",
            vec!["drive-pc.quark.cn", "pc-api.uc.cn"],
            vec![
                "init", "home", "category", "detail", "player", "action", "destroy",
            ],
        ),
        Kind::Duopan => (
            "duopan",
            vec!["sd.sduc.site"],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::MiSou => (
            "misou",
            vec![
                "gesoso.fun",
                "www.gesoso.fun",
                "www.misoso.shop",
                "misoso.shop",
                "www.misopan.fun",
            ],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::WangPan | Kind::Push => (
            if matches!(kind(site), Some(Kind::Push)) {
                "push"
            } else {
                "wangpan"
            },
            vec![
                "api.aliyundrive.com",
                "auth.aliyundrive.com",
                "open.aliyundrive.com",
                "openapi.alipan.com",
                "user.aliyundrive.com",
                "drive-pc.quark.cn",
                "pc-api.uc.cn",
                "pan.baidu.com",
                "d.pcs.baidu.com",
                "api.guangyapan.com",
                "account.guangyapan.com",
                "www.123865.com",
            ],
            vec!["init", "detail", "player", "destroy"],
        ),
        Kind::Ali => (
            "ali",
            vec![
                "api.aliyundrive.com",
                "auth.aliyundrive.com",
                "open.aliyundrive.com",
                "openapi.alipan.com",
                "user.aliyundrive.com",
            ],
            vec!["init", "detail", "player", "destroy"],
        ),
        Kind::PanSearch => (
            "pansearch",
            vec![
                "www.pansearch.me",
                "api.aliyundrive.com",
                "auth.aliyundrive.com",
                "open.aliyundrive.com",
                "openapi.alipan.com",
                "user.aliyundrive.com",
            ],
            vec!["init", "search", "detail", "player", "destroy"],
        ),
        Kind::Bdys => (
            "bdys",
            vec!["cn.bing.com", "vod.bdys.me"],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::Hxq => (
            "hxq",
            vec![],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::Xunlei8 => (
            "xunlei8",
            vec![],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::SeedHub => (
            "seedhub",
            vec!["cn.bing.com"],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::KubaCL => (
            "kubacl",
            vec![],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::Mp4Mov => (
            "mp4mov",
            vec!["www.mp4us.com"],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::New6v => (
            "new6v",
            vec![],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::MeijuTT => (
            "meijutt",
            vec![],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::MeijuMi => (
            "meijumi",
            vec![],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::Yj1211 => (
            "yj1211",
            vec!["live.yj1211.work"],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::Gulu => (
            "gulu",
            vec![],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "detail",
                "search",
                "player",
                "destroy",
            ],
        ),
        Kind::Kugou => (
            "kugou",
            vec![
                "mobilecdnbj.kugou.com",
                "m.kugou.com",
                "www.sq0527.cn",
                "catbox.n13.club",
            ],
            vec!["init", "home", "category", "detail", "player", "destroy"],
        ),
        Kind::Jianpian => (
            "jianpian",
            vec!["dns.alidns.com"],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::JianPian => (
            "jianpian-legacy",
            vec!["api2.rinhome.com", "jpp2ssdk.jianpianupdate.com"],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::Kuaikan => (
            "kuaikan",
            vec!["ctlook.facaishiyi.com"],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::Alllive => (
            "alllive",
            vec![
                "huya.com",
                "www.huya.com",
                "mp.huya.com",
                "live.cdn.huya.com",
                "m.douyu.com",
                "www.douyu.com",
                "api.live.bilibili.com",
            ],
            vec!["init", "home", "category", "detail", "player", "destroy"],
        ),
        Kind::AppDrama2 => (
            "appdrama2",
            vec![],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::Bili => (
            "bili",
            vec![
                "api.bilibili.com",
                "www.bilibili.com",
                "bilivideo.com",
                "bilivideo.cn",
                "bilivideo.net",
                "akamaized.net",
            ],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::AppRJ => (
            "apprj",
            vec![],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::AppGet => (
            "appget",
            vec![],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::AppQi => (
            "appqi",
            vec![],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::AppYQK => (
            "appyqk",
            vec!["yzy0916.n0z6fkpuk.com", "yqk1.app"],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::Sp360 => (
            "sp360",
            vec!["api.web.360kan.com", "api.so.360kan.com"],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::Ikanbot => (
            "ikanbot",
            vec![
                "v.ikanbot.com",
                "v.aikanbot.com",
                "www2.ikanbot.com",
                "www.aikanbot.vip",
            ],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::Czsapp => (
            "czsapp",
            vec!["czspp.com", "www.czys.top"],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::Kanqiu => (
            "kanqiu",
            vec!["www.88kanqiu.la"],
            vec!["init", "home", "category", "detail", "player", "destroy"],
        ),
        Kind::Douban => (
            "douban",
            vec!["frodo.douban.com", "api.douban.com"],
            vec!["init", "home", "category", "destroy"],
        ),
        Kind::SaoHuo => (
            "saohuo",
            vec!["shapp.us"],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::Jpys => (
            "jpys",
            vec!["www.hkybqufgh.com", "www.ghw9zwp5.com"],
            vec![
                "init", "home", "category", "search", "detail", "player", "destroy",
            ],
        ),
        Kind::FirstAid => (
            "firstaid",
            vec!["m.youlai.cn"],
            vec![
                "init", "home", "category", "detail", "player", "search", "destroy",
            ],
        ),
        Kind::Ygp => (
            "ygp",
            vec!["m.douban.com"],
            vec![
                "init", "home", "category", "detail", "search", "player", "destroy",
            ],
        ),
        Kind::Gz360 => (
            "gz360",
            vec![],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::GuaziTY => (
            "guazity",
            vec!["api.46d5umpk.com"],
            vec!["init", "home", "category", "detail", "player", "destroy"],
        ),
        Kind::Dm84 => (
            "dm84",
            vec![],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
        Kind::Ddys => (
            "ddys",
            vec!["ddys.tv", "w.ddys.tv", "www.google.com"],
            vec![
                "init",
                "home",
                "homeVideo",
                "category",
                "search",
                "detail",
                "player",
                "destroy",
            ],
        ),
    };
    let mut domains = domains.into_iter().map(str::to_owned).collect::<Vec<_>>();
    let mut origins = Vec::new();
    let mut configured = vec![
        s(&site["native"], "baseUrl"),
        s(&site["native"], "searchBaseUrl"),
        s(&site["native"], "overseasBaseUrl"),
        s(site, "ext"),
    ];
    if id == "alllive" {
        configured.extend(
            [
                "huyaBaseUrl",
                "huyaProfileBaseUrl",
                "huyaCategoryBaseUrl",
                "douyuBaseUrl",
                "douyuMobileBaseUrl",
                "biliBaseUrl",
            ]
            .map(|field| s(&site["native"], field)),
        );
    }
    if id == "appget"
        && let Ok(ext) = appget::config(site)
    {
        configured.extend([s(&ext, "url"), s(&ext, "host"), s(&ext, "site")]);
    }
    if id == "bili"
        && let Ok(ext) = bili::config(site)
    {
        configured.extend([s(&ext, "json"), s(&ext, "cookie")]);
    }
    if id == "appqi"
        && let Ok(ext) = appqi::config(site)
    {
        configured.push(s(&ext, "url"));
    }
    if id == "saohuo" {
        configured.push(s(&site["native"], "discoveryBaseUrl"));
    }
    if id == "jianpian-legacy" {
        configured.push(s(&site["native"], "p2sBaseUrl"));
    }
    if id == "kugou" {
        configured.extend(
            ["playBaseUrl", "fallbackBaseUrl", "aitingBaseUrl"]
                .map(|field| s(&site["native"], field)),
        );
    }
    if matches!(
        id,
        "ali" | "pansearch" | "wangpan" | "push" | "panmarket" | "duopan" | "misou"
    ) {
        configured.extend(
            [
                "authBaseUrl",
                "openBaseUrl",
                "userBaseUrl",
                "aliBaseUrl",
                "aliAuthBaseUrl",
                "aliOpenBaseUrl",
                "aliUserBaseUrl",
                "quarkBaseUrl",
                "ucBaseUrl",
                "baiduBaseUrl",
                "baiduPcsBaseUrl",
                "guangyaBaseUrl",
                "guangyaAuthBaseUrl",
                "pan123BaseUrl",
                "pan123WebBaseUrl",
            ]
            .map(|field| s(&site["native"], field)),
        );
    }
    if id == "appdrama2"
        && let Ok(ext) = appdrama2::config(site)
    {
        configured.extend([s(&ext, "host"), s(&ext, "site")]);
    }
    for raw in configured {
        if let Ok(url) = Url::parse(&raw)
            && validate_url(&url).is_ok()
        {
            let origin = url.origin().ascii_serialization();
            if !origins.contains(&origin) {
                origins.push(origin);
            }
            if let Some(host) = url.host_str()
                && !domains.iter().any(|value| value == host)
            {
                domains.push(host.to_owned());
            }
        }
    }
    let mut manifest = json!({"id":id,"version":1,"runtime":"rust-native","capabilities":capabilities,"domains":domains,"configuredOrigins":origins,"budget":{"maxResponseBytes":MAX_RESPONSE_BYTES,"maxRequests":MAX_HTTP_REQUESTS,"maxSeconds":300},"params":{"category":{"required":["tid"],"pg":"positive integer","extend":"object"},"search":{"required":["key"],"pg":"positive integer"},"detail":{"required":["ids"]},"player":{"required":["id"]}},"fixture":"spider-native-contract-v1","liveVerified":false});
    if matches!(id, "ali" | "pansearch") {
        manifest["fixture"] = json!(format!("spider-{id}-contract-v1"));
        manifest["protocol"] = json!(if id == "ali" {
            "ali-share-openapi-v1"
        } else {
            "pansearch-next-ali-v1"
        });
        manifest["limits"] = json!({"maxItems":20000,"shareTraversal":"bounded marker paging and recursive folders","media":"opaque Rust callback with account-scoped authorization","externalParser":"not used"});
    }
    if id == "alllive" {
        manifest["fixture"] = json!("spider-alllive-contract-v1");
        manifest["protocol"] = json!("alllive-three-platform-native-v1");
        manifest["limits"] = json!({"maxItems":2048,"platforms":["huya","douyu","bili"],"externalHost":"not used; native room protocols"});
    }
    if id == "czsapp" {
        manifest["fixture"] = json!("spider-czsapp-contract-v1");
        manifest["protocol"] = json!("czsapp-html-aes-iframe-v1");
        manifest["subtitles"] =
            json!({"format":"inline-vtt","maxPacketBytes":2*1024*1024,"maxTextBytes":4*1024*1024});
    }
    if id == "ddys" {
        manifest["fixture"] = json!("spider-ddys-contract-v1");
        manifest["protocol"] = json!("ddys-wordpress-dual-line-v1");
        manifest["params"]["search"]["pg"] =
            json!("1 only; legacy Google search has no verified paging protocol");
        manifest["subtitles"] =
            json!({"format":"inline-vtt","maxPacketBytes":2*1024*1024,"maxTextBytes":4*1024*1024});
    }
    if id == "apprj" {
        manifest["fixture"] = json!("spider-apprj-contract-v1");
        manifest["protocol"] = json!("apprj-v3-multipart-md5-v1");
        manifest["params"]["search"]["pg"] = json!("1 only; legacy search has no paging protocol");
        manifest["limits"] = json!({"maxItems":20000,"maxParsers":32,"externalParser":"source-owned parse_urls in order; no cross-origin redirects","danmaku":"Rust sourceDanmaku title/index matching"});
    }
    if id == "appget" {
        manifest["fixture"] = json!("spider-appget-contract-v1");
        manifest["protocol"] = json!("appget-index-v119-aes-cbc-v1");
        manifest["params"]["search"]["pg"] =
            json!("1 only; legacy search has no verified paging protocol");
        manifest["limits"] = json!({"apiBranch":"getappapi.index","init":"initV119","externalParser":"unsupported; no remote fallback","maxDiscoveryCandidates":32});
    }
    if id == "appqi" {
        manifest["fixture"] = json!("spider-appqi-contract-v1");
        manifest["protocol"] = json!("appqi-pipe-v120-aes-cbc-v1");
        manifest["params"]["search"]["pg"] = json!("1 only; legacy search has no paging protocol");
        manifest["limits"] = json!({"apiBranch":"qijiappapi.index","init":"initV120","filters":"not provided by the installed variant","externalParser":"unsupported; source-owned vodParse only","danmaku":"Rust sourceDanmaku title/index matching"});
    }
    if id == "appyqk" {
        manifest["fixture"] = json!("spider-appyqk-contract-v1");
        manifest["protocol"] = json!("appyqk-json-ordered-md5-v1");
        manifest["params"]["category"]["pg"] =
            json!("1 only; installed category protocol has no paging parameter");
        manifest["params"]["search"]["pg"] =
            json!("1 only; installed search protocol has no paging parameter");
        manifest["limits"] = json!({"maxItems":20000,"maxLines":128,"maxQualities":64,"ext":"fixed endpoints; no installed ext parser","homeVideo":"no installed override","mediaHeaders":"public static UA/Origin/Referer only"});
    }
    if id == "dm84" {
        manifest["fixture"] = json!("spider-dm84-contract-v1");
        manifest["protocol"] = json!("dm84-html-iframe-form-hhjx-v1");
        manifest["params"]["search"]["pg"] =
            json!("1 only; installed search has no paging protocol");
        manifest["limits"] = json!({"maxItems":20000,"maxLines":128,"root":"ext or native.baseUrl required","homeVideo":"no installed override","externalParser":"not used; source iframe form is resolved in Rust","youku":"source-selected VID; anonymous official UPS protocol in Rust; no login, paid-content or trial bypass"});
    }
    if id == "kanqiu" {
        manifest["fixture"] = json!("spider-kanqiu-contract-v1");
        manifest["protocol"] = json!("kanqiu-html-wrapped-base64-v1");
        manifest["params"]["category"]["pg"] =
            json!("1 only; installed category has no paging protocol");
        manifest["limits"] = json!({"maxItems":2048,"maxDecodedBytes":4*1024*1024,"playerParse":1,"externalParser":"not used; unresolved pages continue through Rust local media resolution"});
    }
    if id == "douban" {
        manifest["fixture"] = json!("spider-douban-contract-v1");
        manifest["protocol"] = json!("douban-frodo-wechat-v1");
        manifest["limits"] = json!({"maxItems":20000,"cards":"msearch links start aggregate title search","detailAndPlayer":"no installed overrides"});
    }
    if id == "gz360" {
        manifest["fixture"] = json!("spider-gz360-contract-v1");
        manifest["protocol"] = json!("gz360-device-rsa-aes-cbc-v1");
        manifest["limits"] = json!({"authentication":"source-owned device session established lazily","refreshRetries":1,"externalParser":"not used; native RSA and AES protocol"});
    }
    if id == "guazity" {
        manifest["fixture"] = json!("spider-guazity-contract-v1");
        manifest["protocol"] = json!("guazity-aes-cbc-form-v1");
        manifest["params"]["category"]["pg"] =
            json!("1 only; installed sports schedule has no paging protocol");
        manifest["limits"] = json!({"maxItems":20000,"ext":"no installed parser; fixed source endpoint","homeVideoAndSearch":"no installed overrides","externalParser":"not used; native AES-CBC form protocol"});
    }
    if id == "saohuo" {
        manifest["fixture"] = json!("spider-saohuo-contract-v1");
        manifest["protocol"] = json!("saohuo-html-cookie-iframe-v1");
        manifest["params"]["search"]["pg"] =
            json!("1 only; installed search has no paging protocol");
        manifest["limits"] = json!({"maxItems":20000,"maxLines":128,"homeRecommendations":6,"filters":"installed category request uses tid/pg only; anime filter key 3 retained with alias 4","homeVideo":"no installed override","playerParse":1,"externalParser":"not used; iframe pages continue through Rust local media resolution"});
    }
    if id == "jpys" {
        manifest["fixture"] = json!("spider-jpys-contract-v1");
        manifest["protocol"] = json!("jpys-mw-movie-md5-sha1-v1");
        manifest["params"]["search"]["pg"] =
            json!("1 only; installed search requests pageNum 1 and pageSize 8");
        manifest["limits"] = json!({"maxItems":20000,"homeVideo":"no installed override","signature":"SHA1 of lowercase zero-padded MD5 canonical fields","danmaku":"Rust sourceDanmaku title/index matching","externalParser":"not used; source media URL only"});
    }
    if id == "firstaid" {
        manifest["fixture"] = json!("spider-firstaid-contract-v1");
        manifest["protocol"] = json!("firstaid-html-v1");
        manifest["params"]["category"]["pg"] =
            json!("ignored by installed protocol; fixed page 1/pagecount 1");
        manifest["params"]["search"]["pg"] =
            json!("ignored by installed search; no paging parameter");
        manifest["limits"] = json!({"maxItems":20000,"homeVideo":"no installed override","ext":"no installed parser; fixed source origin","externalParser":"not used; HTML video source extracted in Rust"});
    }
    if id == "ygp" {
        manifest["fixture"] = json!("spider-ygp-contract-v1");
        manifest["protocol"] = json!("douban-coming-soon-trailers-v1");
        manifest["limits"] = json!({"maxItems":2048,"content":"movie metadata and trailers only","homeVideo":"no installed override","externalParser":"not used; direct trailer URL only"});
    }
    if id == "jianpian" {
        manifest["fixture"] = json!("spider-jianpian-contract-v1");
        manifest["protocol"] = json!("jianpian-v2-crumb-xg-v1");
        manifest["transportRequirements"] = json!(["ftp", "tvbox-xg"]);
        manifest["limits"] = json!({"maxItems":20000,"homeVideo":"no installed override","nonHttpPlayback":"opaque Rust P2S HTTP mirror or hash-verified TCP P2P","pendingTransports":["UDP","NAT traversal","compressed peer lists","long-session keepalive"],"externalParser":"not used"});
    }
    if id == "jianpian-legacy" {
        manifest["fixture"] = json!("spider-jianpian-legacy-contract-v1");
        manifest["protocol"] = json!("jianpian-legacy-v365-crumb-xg-v1");
        manifest["params"]["search"]["pg"] =
            json!("1 only; exact JianPian protocol has no search paging");
        manifest["transportRequirements"] = json!(["ftp", "tvbox-xg"]);
        manifest["limits"] = json!({"maxItems":20000,"class":"com.github.catvod.spider.JianPian","nonHttpPlayback":"independent opaque Rust P2S HTTP mirror or hash-verified TCP P2P","pendingTransports":["UDP","NAT traversal","compressed peer lists","long-session keepalive"],"externalParser":"legacy official-site parse=1/jx=1 remains unsupported; no remote fallback"});
    }
    if id == "kuaikan" {
        manifest["fixture"] = json!("spider-kuaikan-contract-v1");
        manifest["protocol"] = json!("kuaikan-md5-aes-cbc-rsa-v1");
        manifest["params"]["search"]["pg"] =
            json!("1 only; recovered protocol searches the first page");
        manifest["limits"] = json!({"maxItems":20000,"maxDecryptedBytes":4194304,"authentication":"native signed login/config session with RSA tickets and AES-CBC","player":"ordered source-configured signed endpoints and recognized HTTP media only","externalParser":"no generic remote fallback or executable source code"});
    }
    if id == "kugou" {
        manifest["fixture"] = json!("spider-kugou-contract-v1");
        manifest["protocol"] = json!("kugou-rank-music-v1");
        manifest["params"]["category"]["pg"] =
            json!("exact string 1 only; installed rank protocol has no paging");
        manifest["limits"] = json!({"maxItems":2048,"maxResponseBytes":4*1024*1024,"homeVideoAndSearch":"no installed overrides","ext":"no installed parser","externalParser":"not used; public fallback HTML parsed in Rust"});
    }
    if id == "gulu" {
        manifest["fixture"] = json!("spider-gulu-contract-v1");
        manifest["protocol"] = json!("gulu-ecdh-protobuf-v2");
        manifest["limits"] = json!({"encryption":"Rust P-256 ECDH, AES-CBC and AES-GCM","opaquePlayback":"source-owned opcode 3/69 when server=true; server=false local parser algorithms remain unmigrated","externalParser":"template URLs are never executed"});
    }
    if matches!(id, "wangpan" | "push") {
        manifest["fixture"] = json!(if id == "push" {
            "spider-push-contract-v1"
        } else {
            "spider-quark-uc-contract-v1"
        });
        manifest["protocol"] = json!(if id == "push" {
            "push-local-cloud-v1"
        } else {
            "wangpan-native-cloud-v1"
        });
        manifest["limits"] = json!({"providers":["ali","quark","uc","baidu","guangya","pan123"],"pendingProviders":[],"credentials":"Rust account store only","externalRuntime":"not used","localFiles":id=="push","additionalCapabilities":["pan123"]});
    }
    if id == "bdys" {
        manifest["fixture"] = json!("spider-bdys-contract-v1");
        manifest["protocol"] = json!("bdys-md5-aes-ecb-gzip-v1");
        manifest["limits"] = json!({"root":"ext or native.baseUrl required","maxItems":20000,"hls":"bounded clear VOD TS only; 3354-byte wrapper and gzip decoded in Rust","maxManifestBytes":1048576,"externalParser":"not used"});
    }
    if id == "hxq" {
        manifest["fixture"] = json!("spider-hxq-contract-v1");
        manifest["protocol"] = json!("hxq-aes-cbc-rslvv4-v1");
        manifest["limits"] = json!({"hls":"Rust recursive context; live refresh, KEY, MAP and Range","segmentedMp4":"bounded inline VOD playlist","externalParser":"not used"});
    }
    if id == "xunlei8" {
        manifest["fixture"] = json!("spider-xunlei8-contract-v1");
        manifest["protocol"] = json!("xunlei8-exact-xyq-html-download-v1");
        manifest["decodeVerified"] = json!(false);
        manifest["limits"] = json!({"root":"ext or native.baseUrl required; no default host","maxResponseBytes":2097152,"maxItems":2048,"maxFieldBytes":8192,"maxPlaybackIdBytes":16384,"pendingTransports":["ed2k","magnet","thunder","tvbox"],"externalParser":"not used; download identifiers preserved, not decoded"});
    }
    if id == "yj1211" {
        manifest["fixture"] = json!("spider-yj1211-contract-v1");
        manifest["protocol"] = json!("yj1211-justlive-json-v1");
        manifest["decodeVerified"] = json!(false);
        manifest["params"]["search"]["pg"] = json!("1 only; exact source has no search paging");
        manifest["limits"] = json!({"maxItems":2048,"maxFilters":13,"maxRoomIdBytes":256,"maxSearchKeyBytes":2048,"maxFieldBytes":16384,"platforms":["douyu","bilibili","huya","cc","douyin"],"qualityKeys":["OD","HD","SD","LD","FD"],"playback":"HTTP(S) only; exact parse=1 and UA preserved","externalParser":"not used; fixed source-owned room API only"});
    }
    if matches!(id, "seedhub" | "kubacl") {
        manifest["fixture"] = json!(format!("spider-{id}-contract-v1"));
        manifest["protocol"] = json!(format!("{id}-exact-xyq-html-download-v1"));
        manifest["decodeVerified"] = json!(false);
        manifest["params"]["search"]["pg"] = json!("1 only; exact source has no search paging");
        manifest["limits"] = json!({"root":"ext or native.baseUrl required; no default host","maxResponseBytes":2097152,"maxItems":2048,"maxFieldBytes":8192,"maxPlaybackIdBytes":16384,"pendingTransports":["ed2k","magnet","thunder","tvbox"],"externalParser":"not used; source download identifiers are preserved, not decoded"});
    }
    if matches!(id, "mp4mov" | "new6v") {
        manifest["fixture"] = json!(format!("spider-{id}-contract-v1"));
        manifest["protocol"] = json!(if id == "mp4mov" {
            "mp4mov-html-aes-search-v1"
        } else {
            "new6v-empirecms-html-v1"
        });
        manifest["decodeVerified"] = json!(false);
        manifest["limits"] = json!({"root":if id == "mp4mov" { "ext or native.baseUrl override; recovered mp4us.com default" } else { "ext or native.baseUrl required; no default host" },"maxResponseBytes":2097152,"maxItems":2048,"maxFieldBytes":8192,"maxPlaybackIdBytes":16384,"pendingTransports":["ed2k","magnet","tvbox"],"externalParser":"not used; download identifiers preserved, not decoded"});
    }
    if matches!(id, "meijutt" | "meijumi") {
        manifest["fixture"] = json!(format!("spider-{id}-contract-v1"));
        manifest["protocol"] = json!(if id == "meijutt" {
            "meijutt-exact-xyq-gb2312-download-v1"
        } else {
            "meijumi-exact-xyq-html-download-v1"
        });
        manifest["decodeVerified"] = json!(false);
        manifest["params"]["search"]["pg"] = json!("1 only; exact source has no search paging");
        manifest["limits"] = json!({"root":"ext or native.baseUrl required; no default host","maxResponseBytes":2097152,"maxItems":2048,"maxFieldBytes":8192,"maxPlaybackIdBytes":16384,"pendingTransports":["ed2k","magnet","thunder","tvbox"],"externalParser":"not used; source download identifiers are preserved, not decoded"});
    }
    if id == "bili" {
        manifest["fixture"] = json!("spider-bili-contract-v1");
        manifest["protocol"] = json!("bili-web-wbi-dash-v1");
        manifest["limits"] = json!({"maxItems":512,"maxEpisodes":2048,"maxDashRepresentations":64,"login":"configured Cookie only; interactive login unsupported","paidAndDrm":"unsupported with explicit diagnostics","multiSegmentDurl":"Rust validated FLV multipart; native mpegts.js timeline","maxFlvSegments":256});
    }
    if id == "appdrama2" {
        manifest["fixture"] = json!("spider-appdrama2-contract-v1");
        manifest["protocol"] = json!("appdrama2-proto-v5-rsa-aes-v1");
        manifest["limits"] = json!({"maxItems":20000,"maxProtobufFields":100000,"rsaBits":"1024–4096","externalParser":"unsupported; source-owned videoUsableUrl only"});
    }
    Some(manifest)
}

trait SourceAdapter: Send + Sync {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>>;

    fn open_jianpian<'a>(
        &'a self,
        _target: &'a Value,
        _request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<JianpianReader>> {
        Box::pin(async { bail!("此原生 Spider 不提供 Jianpian P2P 媒体") })
    }
}

struct NativeCloud {
    ali: ali::Ali,
    quark_uc: quark_uc::QuarkUc,
    baidu: baidu::Baidu,
    guangya: guangya::Guangya,
    pan123: pan123::Pan123,
}
impl NativeCloud {
    fn new(site: &Value, store: Arc<crate::storage::Store>) -> Result<Self> {
        let mut ali_site = site.clone();
        if matches!(kind(site), Some(Kind::Duopan)) {
            ali_site["ext"] = json!("");
        }
        if ali_site["native"].is_null() {
            ali_site["native"] = json!({});
        }
        let native = ali_site["native"]
            .as_object_mut()
            .context("网盘 native 配置必须为对象")?;
        for (from, to) in [
            ("aliBaseUrl", "baseUrl"),
            ("aliAuthBaseUrl", "authBaseUrl"),
            ("aliOpenBaseUrl", "openBaseUrl"),
            ("aliUserBaseUrl", "userBaseUrl"),
        ] {
            if let Some(value) = native.remove(from) {
                native.insert(to.to_owned(), value);
            }
        }
        Ok(Self {
            ali: ali::Ali::new(&ali_site, store.clone())?,
            quark_uc: quark_uc::QuarkUc::new(site, store.clone())?,
            baidu: baidu::Baidu::new(site, store.clone())?,
            guangya: guangya::Guangya::new(site, store.clone())?,
            pan123: pan123::Pan123::new(site, store)?,
        })
    }
}
impl SourceAdapter for NativeCloud {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let mut params = params.clone();
            let provider = if method == "detail" {
                let raw = params["ids"]
                    .as_array()
                    .and_then(|ids| ids.first())
                    .and_then(Value::as_str)
                    .or_else(|| params["id"].as_str())
                    .context("网盘详情缺少分享地址")?;
                let (provider, link) = push::share_target(raw)?.context("网盘分享链接不受支持")?;
                params["ids"] = json!([link]);
                provider.to_owned()
            } else if method == "media" {
                params["target"]["provider"]
                    .as_str()
                    .unwrap_or("ali")
                    .to_owned()
            } else if let Some(provider) = params["cloudProvider"].as_str() {
                provider.to_owned()
            } else {
                let id = s(&params, "id");
                let flag = s(&params, "flag");
                if id.starts_with("quark-uc-play:") {
                    "quark-uc".into()
                } else if id.starts_with("baidu-play:") {
                    "baidu".into()
                } else if id.starts_with("guangya-play:") {
                    "guangya".into()
                } else if pan123::accepts_player(&id) {
                    "pan123".into()
                } else if flag.contains("夸克") {
                    "quark".into()
                } else if flag.contains("UC") {
                    "uc".into()
                } else if flag.contains("B度") {
                    "baidu".into()
                } else if flag.starts_with("GY") {
                    "guangya".into()
                } else if flag.starts_with("123") {
                    "pan123".into()
                } else {
                    "ali".into()
                }
            };
            if matches!(provider.as_str(), "quark" | "uc") {
                params["cloudProvider"] = json!(provider);
            }
            match provider.as_str() {
                "ali" => self.ali.call(method, &params, request).await,
                "quark" | "uc" | "quark-uc" => self.quark_uc.call(method, &params, request).await,
                "baidu" => self.baidu.call(method, &params, request).await,
                "guangya" => self.guangya.call(method, &params, request).await,
                "123" | "pan123" => self.pan123.call(method, &params, request).await,
                _ => bail!("网盘提供方无效"),
            }
        })
    }
}

#[derive(Default)]
pub(super) struct NativeSpiders {
    adapters: Mutex<HashMap<String, Arc<NativeSession>>>,
}
struct NativeSession {
    id: String,
    adapter: Arc<dyn SourceAdapter>,
    cancel: CancellationToken,
}
pub(crate) struct JianpianStream {
    pub reader: JianpianReader,
    pub stopped: CancellationToken,
}
fn adapter_identity(site: &Value) -> Result<String> {
    Ok(serde_json::to_string(&json!([
        site["sourceId"],
        site["key"],
        site["spiderClass"],
        site["ext"],
        site["native"],
        site["header"]
    ]))?)
}
impl NativeSpiders {
    pub async fn playback_lifetime(
        &self,
        site: &Value,
        generation: &str,
    ) -> Result<CancellationToken> {
        let adapters = self.adapters.lock().await;
        let session = adapters
            .get(&adapter_identity(site)?)
            .filter(|session| session.id == generation && !session.cancel.is_cancelled())
            .context("原生播放实例已失效，请重新解析播放")?;
        Ok(session.cancel.child_token())
    }
    pub async fn stop(&self) {
        for (_, session) in self.adapters.lock().await.drain() {
            session.cancel.cancel();
        }
    }
    pub async fn open_jianpian(
        &self,
        site: &Value,
        target: &Value,
        cancel: &CancellationToken,
        store: &Arc<crate::storage::Store>,
    ) -> Result<JianpianStream> {
        anyhow::ensure!(
            matches!(kind(site), Some(Kind::Jianpian | Kind::JianPian)),
            "P2P 媒体只能来自 Jianpian 原生适配器"
        );
        let session = self
            .adapters
            .lock()
            .await
            .get(&adapter_identity(site)?)
            .cloned()
            .context("Jianpian 原生实例已失效，请重新解析播放")?;
        let mut request = Request::new(site, 60.0, cancel)?;
        request.store = Some(store);
        let reader = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("请求已取消"),
            _ = session.cancel.cancelled() => bail!("原生 Spider 实例已销毁"),
            result = tokio::time::timeout(Duration::from_secs(60), session.adapter.open_jianpian(target, &mut request)) => result.context("Jianpian P2P 媒体连接整体超时")??,
        };
        Ok(JianpianStream {
            reader,
            stopped: session.cancel.clone(),
        })
    }
    pub async fn call(
        &self,
        site: &Value,
        method: &str,
        params: &Value,
        timeout: f64,
        cancel: &CancellationToken,
        context: CallContext<'_>,
    ) -> Result<Value> {
        let CallContext { store, account } = context;
        let accounts = Accounts::new(store.clone());
        if let Some(account) = &account {
            anyhow::ensure!(method == "media", "账号媒体上下文仅能用于内部媒体请求");
            account.verify(&accounts)?;
        }
        // Capture before the adapter dispatch lock can yield to an account switch.
        let account_snapshot = if (method == "player"
            || (method == "media" && matches!(kind(site), Some(Kind::Ali))))
            && account.is_none()
            && matches!(
                kind(site),
                Some(
                    Kind::Ali
                        | Kind::PanSearch
                        | Kind::WangPan
                        | Kind::Push
                        | Kind::MiSou
                        | Kind::Duopan
                )
            ) {
            Some(account_scope_snapshot(store)?)
        } else {
            None
        };
        let manifest = native_manifest(site).context("没有匹配的 Rust 原生 Spider")?;
        let identity = adapter_identity(site)?;
        if method == "destroy" {
            let session = self.adapters.lock().await.remove(&identity);
            let destroyed = session.is_some();
            if let Some(session) = session {
                session.cancel.cancel();
            }
            return Ok(json!({"destroyed":destroyed,"adapter":manifest["id"]}));
        }
        let internal_media = method == "media"
            && matches!(
                kind(site),
                Some(
                    Kind::Ali
                        | Kind::PanSearch
                        | Kind::WangPan
                        | Kind::Push
                        | Kind::MiSou
                        | Kind::Duopan
                        | Kind::Jianpian
                        | Kind::JianPian
                )
            );
        if !internal_media
            && !manifest["capabilities"]
                .as_array()
                .is_some_and(|items| items.iter().any(|v| v == method))
        {
            bail!("Rust 原生 Spider {} 不支持 {method} 能力", manifest["id"]);
        }
        let adapter = {
            let mut adapters = self.adapters.lock().await;
            if let Some(adapter) = adapters.get(&identity) {
                adapter.clone()
            } else {
                let adapter: Arc<dyn SourceAdapter> = match kind(site)
                    .context("原生 Spider 类型缺失")?
                {
                    Kind::Config => Arc::new(config::Config::new(store.clone())),
                    Kind::Ali => Arc::new(ali::Ali::new(site, store.clone())?),
                    Kind::PanSearch => Arc::new(pansearch::PanSearch::new(site, store.clone())?),
                    Kind::PanMarket => Arc::new(panmarket::PanMarket::new(
                        site,
                        store.clone(),
                        Arc::new(quark_uc::QuarkUc::new(site, store.clone())?),
                    )?),
                    Kind::WangPan => Arc::new(NativeCloud::new(site, store.clone())?),
                    Kind::Duopan => Arc::new(duopan::Duopan::new(
                        site,
                        Arc::new(NativeCloud::new(site, store.clone())?),
                    )?),
                    Kind::MiSou => Arc::new(misou::MiSou::new(
                        site,
                        Arc::new(NativeCloud::new(site, store.clone())?),
                    )?),
                    Kind::Push => Arc::new(push::Push::new(Arc::new(NativeCloud::new(
                        site,
                        store.clone(),
                    )?))),
                    Kind::Alllive => Arc::new(alllive::Alllive::new(site)?),
                    Kind::AppDrama2 => Arc::new(appdrama2::AppDrama2::new(site)?),
                    Kind::AppGet => Arc::new(appget::AppGet::new(site)?),
                    Kind::AppQi => Arc::new(appqi::AppQi::new(site)?),
                    Kind::AppRJ => Arc::new(apprj::AppRJ::new(site)?),
                    Kind::AppYQK => Arc::new(appyqk::AppYQK::new(site)?),
                    Kind::Bdys => Arc::new(bdys::Bdys::new(site)?),
                    Kind::Bili => Arc::new(bili::Bili::new(site)?),
                    Kind::Sp360 => Arc::new(sp360::Sp360::new(site)?),
                    Kind::Ikanbot => Arc::new(ikanbot::Ikanbot::new(site)?),
                    Kind::Czsapp => Arc::new(czsapp::Czsapp::new(site)?),
                    Kind::Ddys => Arc::new(ddys::Ddys::new(site)?),
                    Kind::Dm84 => Arc::new(dm84::Dm84::new(site)?),
                    Kind::Douban => Arc::new(douban::Douban::new(site)?),
                    Kind::Gz360 => Arc::new(gz360::Gz360::new(site)?),
                    Kind::GuaziTY => Arc::new(guazity::GuaziTY::new(site)?),
                    Kind::Kanqiu => Arc::new(kanqiu::Kanqiu::new(site)?),
                    Kind::SaoHuo => Arc::new(saohuo::SaoHuo::new(site)?),
                    Kind::Jpys => Arc::new(jpys::Jpys::new(site)?),
                    Kind::FirstAid => Arc::new(firstaid::FirstAid::new(site)?),
                    Kind::Ygp => Arc::new(ygp::Ygp::new(site)?),
                    Kind::Jianpian => Arc::new(jianpian::Jianpian::new(site)?),
                    Kind::JianPian => Arc::new(jianpian_legacy::JianPian::new(site)?),
                    Kind::Kuaikan => Arc::new(kuaikan::Kuaikan::new(site)?),
                    Kind::Kugou => Arc::new(kugou::Kugou::new(site)?),
                    Kind::Gulu => Arc::new(gulu::Gulu::new(site)?),
                    Kind::Hxq => Arc::new(hxq::Hxq::new(site)?),
                    Kind::Xunlei8 => Arc::new(xunlei8::Xunlei8::new(site)?),
                    Kind::Yj1211 => Arc::new(yj1211::Yj1211::new(site)?),
                    Kind::SeedHub => Arc::new(seed_hub::SeedHub::new(site)?),
                    Kind::KubaCL => Arc::new(kuba_cl::KubaCL::new(site)?),
                    Kind::Mp4Mov => Arc::new(mp4mov::Mp4Mov::new(site)?),
                    Kind::New6v => Arc::new(new6v::New6v::new(site)?),
                    Kind::MeijuTT => Arc::new(meiju_tt::MeijuTT::new(site)?),
                    Kind::MeijuMi => Arc::new(meiju_mi::MeijuMi::new(site)?),
                };
                let session = Arc::new(NativeSession {
                    id: uuid::Uuid::new_v4().to_string(),
                    adapter,
                    cancel: CancellationToken::new(),
                });
                adapters.insert(identity, session.clone());
                session
            }
        };
        if method == "init" {
            return Ok(json!({"initialized":true,"manifest":manifest}));
        }
        let seconds = if timeout.is_finite() {
            timeout.clamp(1.0, 300.0)
        } else {
            30.0
        };
        let mut request = Request::new(site, seconds, cancel)?;
        request.store = Some(store);
        request.account_snapshot = account_snapshot;
        request.account_guard = account.map(|scope| (accounts.clone(), scope));
        if method == "detail" {
            request.detail_account_guards = Some(Vec::new());
        }
        request.assert_account_scope()?;
        let mut result = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("请求已取消"),
            _ = adapter.cancel.cancelled() => bail!("原生 Spider 实例已销毁"),
            result = tokio::time::timeout(Duration::from_secs_f64(seconds), adapter.adapter.call(method, params, &mut request)) => result.context("Rust 原生 Spider 请求整体超时")?,
        }?;
        request.assert_account_scope()?;
        if method == "player" {
            if !result["flvSegments"].is_null() {
                result["_nativeSession"] = json!(adapter.id);
            }
            if let Some(provider) = playback_provider(&result)? {
                result[ACCOUNT_SCOPE_FIELD] = json!(request.account_scope(provider, &accounts)?);
            } else if let Some(output) = result.as_object_mut() {
                output.remove(ACCOUNT_SCOPE_FIELD);
            }
        }
        Ok(result)
    }
}

struct Request<'a> {
    client: Client,
    headers: Value,
    timeout: f64,
    cancel: &'a CancellationToken,
    remaining: usize,
    header_origin: url::Origin,
    allow_ikanbot_aliases: bool,
    response_cookies: Vec<String>,
    store: Option<&'a Arc<crate::storage::Store>>,
    account_snapshot: Option<Value>,
    account_guard: Option<(Accounts, AccountScope)>,
    detail_account_guards: Option<Vec<(Accounts, AccountScope)>>,
}
impl<'a> Request<'a> {
    fn new(site: &Value, timeout: f64, cancel: &'a CancellationToken) -> Result<Self> {
        let default = match kind(site) {
            Some(Kind::Ali) => ali::DEFAULT_ROOT.to_owned(),
            Some(Kind::PanSearch) => pansearch::DEFAULT_ROOT.to_owned(),
            Some(Kind::PanMarket) => "https://drive-pc.quark.cn/".to_owned(),
            Some(Kind::WangPan | Kind::Push) => "https://www.alipan.com/".to_owned(),
            Some(Kind::MiSou) => misou::DEFAULT_ROOT.to_owned(),
            Some(Kind::Duopan) => duopan::DEFAULT_ROOT.to_owned(),
            Some(Kind::Config) => "http://127.0.0.1/".to_owned(),
            Some(Kind::Jianpian) => jianpian::configured_root(site)?,
            Some(Kind::JianPian) => jianpian_legacy::configured_root(site)?,
            Some(Kind::Kuaikan) => kuaikan::DEFAULT_ROOT.to_owned(),
            Some(Kind::Kugou) => kugou::DEFAULT_ROOT.to_owned(),
            Some(Kind::Gulu) => gulu::DEFAULT_ROOT.to_owned(),
            Some(Kind::Hxq) => hxq::DEFAULT_ROOT.to_owned(),
            Some(Kind::Xunlei8) => xunlei8::configured_root(site)?,
            Some(Kind::Yj1211) => yj1211::DEFAULT_ROOT.to_owned(),
            Some(Kind::SeedHub) => seed_hub::configured_root(site)?,
            Some(Kind::KubaCL) => kuba_cl::configured_root(site)?,
            Some(Kind::Mp4Mov) => mp4mov::configured_root(site)?,
            Some(Kind::New6v) => new6v::configured_root(site)?,
            Some(Kind::MeijuTT) => meiju_tt::configured_root(site)?,
            Some(Kind::MeijuMi) => meiju_mi::configured_root(site)?,
            Some(Kind::Bdys) => bdys::configured_root(site)?,
            Some(Kind::Alllive) => "https://www.huya.com/".to_owned(),
            Some(Kind::AppDrama2) => {
                let ext = appdrama2::config(site)?;
                let host = s(&ext, "host");
                if host.is_empty() {
                    s(&ext, "site")
                } else {
                    host
                }
            }
            Some(Kind::AppGet) => {
                let ext = appget::config(site)?;
                ["url", "host", "site"]
                    .into_iter()
                    .map(|key| s(&ext, key))
                    .find(|value| !value.is_empty())
                    .unwrap_or_default()
            }
            Some(Kind::AppQi) => s(&appqi::config(site)?, "url"),
            Some(kind @ (Kind::Ikanbot | Kind::Czsapp)) => {
                let ext = s(site, "ext");
                if crate::http::is_http_url(&ext) {
                    ext
                } else {
                    match kind {
                        Kind::Ikanbot => "https://www2.ikanbot.com/",
                        _ => "https://czspp.com/",
                    }
                    .to_owned()
                }
            }
            Some(Kind::Ddys) => "https://ddys.tv/".to_owned(),
            Some(Kind::Bili) => "https://api.bilibili.com/".to_owned(),
            Some(Kind::AppRJ | Kind::Dm84) => s(site, "ext"),
            Some(Kind::AppYQK) => appyqk::DEFAULT_ROOT.to_owned(),
            Some(Kind::Kanqiu) => kanqiu::configured_root(site)?,
            Some(Kind::Douban) => douban::DEFAULT_ROOT.to_owned(),
            Some(Kind::Gz360) => gz360::configured_root(site)?,
            Some(Kind::GuaziTY) => guazity::DEFAULT_ROOT.to_owned(),
            Some(Kind::SaoHuo) => saohuo::configured_root(site)?,
            Some(Kind::Jpys) => jpys::DEFAULT_ROOT.to_owned(),
            Some(Kind::FirstAid) => firstaid::DEFAULT_ROOT.to_owned(),
            Some(Kind::Ygp) => ygp::DEFAULT_ROOT.to_owned(),
            _ => "https://api.web.360kan.com/".to_owned(),
        };
        let header_origin = if matches!(
            kind(site),
            Some(Kind::AppGet | Kind::AppDrama2 | Kind::AppQi)
        ) && s(&site["native"], "baseUrl").is_empty()
        {
            let url = Url::parse(&default).context("原生源配置地址无效")?;
            validate_url(&url)?;
            url.origin()
        } else {
            base_url(site, "baseUrl", &default)?.origin()
        };
        Ok(Self {
            client: Client::builder()
                .user_agent(DEFAULT_UA)
                .connect_timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            headers: site.get("header").cloned().unwrap_or_else(|| json!({})),
            timeout,
            cancel,
            remaining: MAX_HTTP_REQUESTS,
            header_origin,
            allow_ikanbot_aliases: matches!(kind(site), Some(Kind::Ikanbot)),
            response_cookies: Vec::new(),
            store: None,
            account_snapshot: None,
            account_guard: None,
            detail_account_guards: None,
        })
    }
    fn account_scope(&mut self, provider: Provider, accounts: &Accounts) -> Result<String> {
        self.assert_account_scope()?;
        if let Some((original, guard)) = &self.account_guard {
            anyhow::ensure!(guard.provider == provider, "原生媒体不能混用不同账号");
            guard.verify(original)?;
            guard.verify(accounts)?;
            return Ok(guard.scope.clone());
        }
        if let Some(guards) = &self.detail_account_guards
            && let Some((_, guard)) = guards.iter().find(|(_, guard)| guard.provider == provider)
        {
            guard.verify(accounts)?;
            return Ok(guard.scope.clone());
        }
        let scope = if let Some(snapshot) = &self.account_snapshot {
            match &snapshot[provider.key()] {
                Value::String(scope) => scope.clone(),
                Value::Null if provider == Provider::Ali => ANONYMOUS_ALI_SCOPE.to_owned(),
                _ => bail!("原播放账号不存在，请重新打开分享"),
            }
        } else if provider == Provider::Ali
            && accounts
                .credentials(provider)?
                .as_object()
                .is_some_and(serde_json::Map::is_empty)
        {
            ANONYMOUS_ALI_SCOPE.to_owned()
        } else {
            accounts.scope(provider)?
        };
        let guard = AccountScope::from_playback(provider, scope)?;
        guard.verify(accounts)?;
        let scope = guard.scope.clone();
        if let Some(guards) = &mut self.detail_account_guards {
            // Aggregated detail may list several clouds; retain every scope so a
            // later segment cannot silently adopt an account switched mid-request.
            guards.push((accounts.clone(), guard));
        } else {
            self.account_guard = Some((accounts.clone(), guard));
        }
        Ok(scope)
    }
    fn assert_account_scope(&self) -> Result<()> {
        if let Some((accounts, guard)) = &self.account_guard {
            guard.verify(accounts)?;
        }
        if let Some(guards) = &self.detail_account_guards {
            for (accounts, guard) in guards {
                guard.verify(accounts)?;
            }
        }
        Ok(())
    }
    async fn json(&mut self, initial: Url, defaults: &Value) -> Result<Value> {
        let (bytes, _) = self.bytes(initial, defaults).await?;
        let payload: Value = serde_json::from_slice(&bytes).context("源未返回合法 JSON")?;
        if payload
            .get("errno")
            .is_some_and(|n| !matches!(text(n).as_str(), "0" | ""))
        {
            bail!("源接口返回错误代码 {}", text(&payload["errno"]));
        }
        Ok(payload)
    }
    async fn text(&mut self, initial: Url, defaults: &Value) -> Result<String> {
        let (bytes, content_type) = self.bytes(initial, defaults).await?;
        Ok(crate::http::decode(&bytes, &content_type))
    }
    async fn bytes(&mut self, initial: Url, defaults: &Value) -> Result<(Vec<u8>, String)> {
        self.send_bytes(
            initial,
            defaults,
            reqwest::Method::GET,
            None,
            MAX_RESPONSE_BYTES,
        )
        .await
    }
    async fn post_form(
        &mut self,
        address: Url,
        defaults: &Value,
        form: &[(String, String)],
    ) -> Result<Value> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                form.iter()
                    .map(|(key, value)| (key.as_str(), value.as_str())),
            )
            .finish()
            .into_bytes();
        let (bytes, _) = self
            .send_bytes(
                address,
                defaults,
                reqwest::Method::POST,
                Some((body, "application/x-www-form-urlencoded")),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        serde_json::from_slice(&bytes).context("源表单接口未返回合法 JSON")
    }
    async fn send_bytes(
        &mut self,
        initial: Url,
        defaults: &Value,
        method: reqwest::Method,
        body: Option<(Vec<u8>, &'static str)>,
        limit: usize,
    ) -> Result<(Vec<u8>, String)> {
        let (status, bytes, content_type) = self
            .send_bytes_status(initial, defaults, method, body, limit)
            .await?;
        if status != StatusCode::OK.as_u16() {
            bail!("原生 Spider HTTP {status}");
        }
        Ok((bytes, content_type))
    }
    async fn send_bytes_status(
        &mut self,
        initial: Url,
        defaults: &Value,
        mut method: reqwest::Method,
        mut body: Option<(Vec<u8>, &'static str)>,
        limit: usize,
    ) -> Result<(u16, Vec<u8>, String)> {
        validate_url(&initial)?;
        let mut address = initial.clone();
        let mut headers = self.request_headers(&initial, defaults)?;
        self.response_cookies.clear();
        for _ in 0..=5 {
            self.assert_account_scope()?;
            self.remaining = self
                .remaining
                .checked_sub(1)
                .context("原生 Spider 超过 HTTP 请求预算")?;
            let mut builder = self
                .client
                .request(method.clone(), address.clone())
                .headers(headers.clone())
                .timeout(Duration::from_secs_f64(self.timeout));
            if let Some((body, content_type)) = &body {
                builder = builder
                    .header(header::CONTENT_TYPE, *content_type)
                    .body(body.clone());
            }
            let response = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => bail!("请求已取消"),
                response = builder.send() => response.map_err(|e|e.without_url()).context("原生 Spider 网络请求失败")?,
            };
            self.assert_account_scope()?;
            if response.status().is_redirection() {
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .context("源重定向缺少 Location")?
                    .to_str()?;
                let next = address.join(location).context("源重定向地址无效")?;
                validate_url(&next)?;
                if !self.allows_redirect(&initial, &next) {
                    bail!("原生 Spider 拒绝跨域重定向；请更新源端点配置");
                }
                if address.origin() != next.origin() {
                    headers = public_headers(&headers);
                }
                if response.status() == StatusCode::SEE_OTHER
                    || (method == reqwest::Method::POST
                        && matches!(
                            response.status(),
                            StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND
                        ))
                {
                    method = reqwest::Method::GET;
                    body = None;
                    headers.remove(header::CONTENT_TYPE);
                }
                address = next;
                continue;
            }
            let status = response.status().as_u16();
            self.response_cookies = response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .filter_map(|value| value.split(';').next())
                .filter(|value| value.len() <= 4096 && value.contains('='))
                .take(32)
                .map(str::to_owned)
                .collect();
            if response.content_length().is_some_and(|n| n > limit as u64) {
                bail!("源响应超过 {}MB 上限", limit / 1024 / 1024);
            }
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let mut bytes = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = tokio::select! { biased; _ = self.cancel.cancelled() => bail!("请求已取消"), item = stream.next() => item }
            {
                self.assert_account_scope()?;
                let chunk = chunk
                    .map_err(|e| e.without_url())
                    .context("读取原生源响应失败")?;
                if bytes.len().saturating_add(chunk.len()) > limit {
                    bail!("源响应超过 {}MB 上限", limit / 1024 / 1024);
                }
                bytes.extend_from_slice(&chunk);
            }
            self.assert_account_scope()?;
            return Ok((status, bytes, content_type));
        }
        bail!("原生 Spider 重定向超过 5 次")
    }
    fn allows_redirect(&self, initial: &Url, target: &Url) -> bool {
        initial.origin() == target.origin()
            || (self.allow_ikanbot_aliases && same_source_origin(initial, target))
    }
    fn request_headers(&self, initial: &Url, defaults: &Value) -> Result<header::HeaderMap> {
        let mut headers = defaults.clone();
        crate::model::merge(&mut headers, &self.headers);
        let headers = header_map(&headers)?;
        if headers.contains_key(header::PROXY_AUTHORIZATION) {
            bail!("源请求头不能包含代理凭据");
        }
        Ok(if initial.origin() != self.header_origin {
            public_headers(&headers)
        } else {
            headers
        })
    }
    async fn redirect_target(&mut self, address: Url, defaults: &Value) -> Result<Url> {
        self.assert_account_scope()?;
        validate_url(&address)?;
        let headers = self.request_headers(&address, defaults)?;
        self.remaining = self
            .remaining
            .checked_sub(1)
            .context("原生 Spider 超过 HTTP 请求预算")?;
        let response = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => bail!("请求已取消"),
            result = self.client.get(address.clone()).headers(headers).timeout(Duration::from_secs_f64(self.timeout)).send() => result.map_err(|error|error.without_url()).context("原生 Spider 重定向请求失败")?,
        };
        self.assert_account_scope()?;
        if !matches!(
            response.status(),
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            bail!(
                "源媒体解析没有返回重定向：HTTP {}",
                response.status().as_u16()
            );
        }
        let location = response
            .headers()
            .get(header::LOCATION)
            .context("源媒体重定向缺少 Location")?
            .to_str()?;
        let target = address.join(location).context("源媒体重定向地址无效")?;
        validate_url(&target)?;
        Ok(target)
    }
    async fn probe_head(&mut self, address: Url, defaults: &Value) -> Result<bool> {
        self.assert_account_scope()?;
        validate_url(&address)?;
        self.remaining = self
            .remaining
            .checked_sub(1)
            .context("原生 Spider 超过 HTTP 请求预算")?;
        let headers = public_headers(&self.request_headers(&address, defaults)?);
        let response = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => bail!("请求已取消"),
            result = self.client.head(address).headers(headers).timeout(Duration::from_secs_f64(self.timeout)).send() => result,
        };
        self.assert_account_scope()?;
        match response {
            Ok(response) => Ok(matches!(
                response.status(),
                StatusCode::OK | StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND
            )),
            Err(error) if error.is_connect() || error.is_timeout() => Ok(false),
            Err(error) => Err(error.without_url()).context("原生 Spider 端点探测失败"),
        }
    }
}

fn validate_url(url: &Url) -> Result<()> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        bail!("源地址必须使用无凭据、无片段的 HTTP 或 HTTPS URL");
    }
    Ok(())
}
fn same_source_origin(from: &Url, to: &Url) -> bool {
    if from.origin() == to.origin() {
        return true;
    }
    const IKANBOT_HOSTS: [&str; 4] = [
        "v.ikanbot.com",
        "v.aikanbot.com",
        "www2.ikanbot.com",
        "www.aikanbot.vip",
    ];
    [from, to].iter().all(|u| {
        u.scheme() == "https"
            && u.port_or_known_default() == Some(443)
            && u.host_str()
                .is_some_and(|host| IKANBOT_HOSTS.contains(&host))
    })
}
fn public_headers(headers: &header::HeaderMap) -> header::HeaderMap {
    let mut public = header::HeaderMap::new();
    for name in [header::USER_AGENT, header::ACCEPT, header::ACCEPT_LANGUAGE] {
        if let Some(value) = headers.get(&name) {
            public.insert(name, value.clone());
        }
    }
    public
}
fn base_url(site: &Value, field: &str, default: &str) -> Result<Url> {
    let raw = s(&site["native"], field);
    let mut url =
        Url::parse(if raw.is_empty() { default } else { &raw }).context("原生源端点格式无效")?;
    validate_url(&url)?;
    if url.query().is_some() {
        bail!("原生源 base URL 不能带查询参数");
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url)
}
fn page(params: &Value) -> Result<usize> {
    let value = params
        .get("pg")
        .or_else(|| params.get("page"))
        .map(text)
        .unwrap_or_else(|| "1".to_owned());
    let page: usize = value.parse().context("分页参数必须为正整数")?;
    if page == 0 || page > 100_000 {
        bail!("分页参数超过允许范围");
    }
    Ok(page)
}
fn first_id(params: &Value) -> Result<String> {
    let ids = params["ids"].as_array().context("详情需要 ids 数组")?;
    if ids.len() != 1 {
        bail!("该源详情每次需要一个 ID");
    }
    let id = text(&ids[0]);
    if id.is_empty() || id.len() > 8192 {
        bail!("详情 ID 为空或过长");
    }
    Ok(id)
}
fn string_array(value: &Value) -> String {
    value
        .as_array()
        .map(|a| a.iter().map(text).collect::<Vec<_>>().join("/"))
        .unwrap_or_else(|| text(value))
}
fn http_media(value: &str) -> Result<String> {
    let value = if value.starts_with("//") {
        format!("https:{value}")
    } else {
        value.to_owned()
    };
    let url = Url::parse(&value).context("源返回的媒体地址无效")?;
    validate_url(&url)?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn aggregated_detail_reuses_each_scope_and_rejects_either_account_switch_during_http() {
        use axum::{Router, http::Uri, routing::get};
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let accounts = Accounts::new(store.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let router = Router::new().fallback(get({
            let accounts = accounts.clone();
            move |uri: Uri| {
                let accounts = accounts.clone();
                async move {
                    let provider = if uri.path() == "/quark" {
                        Provider::Quark
                    } else {
                        Provider::Uc
                    };
                    accounts
                        .set_primary(provider, "replacement-account")
                        .unwrap();
                    "must-not-publish"
                }
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        for switched in [Provider::Quark, Provider::Uc] {
            accounts
                .set_primary(Provider::Quark, "quark-original")
                .unwrap();
            accounts.set_primary(Provider::Uc, "uc-original").unwrap();
            let cancel = CancellationToken::new();
            let mut request = Request::new(
                &json!({"spiderClass":"com.github.catvod.spider.Duopan","native":{"baseUrl":base.as_str()}}),
                5.0,
                &cancel,
            ).unwrap();
            request.detail_account_guards = Some(Vec::new());
            let quark = request.account_scope(Provider::Quark, &accounts).unwrap();
            let uc = request.account_scope(Provider::Uc, &accounts).unwrap();
            assert_eq!(
                request.account_scope(Provider::Quark, &accounts).unwrap(),
                quark
            );
            assert_eq!(request.account_scope(Provider::Uc, &accounts).unwrap(), uc);
            assert!(request.account_guard.is_none());
            assert_eq!(request.detail_account_guards.as_ref().unwrap().len(), 2);
            request.assert_account_scope().unwrap();
            let error = request
                .text(base.join(switched.key()).unwrap(), &json!({}))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("账号已清除或切换"));
            let before = store.read("cloud-accounts", json!({})).unwrap();
            for provider in [Provider::Quark, Provider::Uc] {
                assert!(request.account_scope(provider, &accounts).is_err());
            }
            assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
        }
        server.abort();
    }

    #[tokio::test]
    async fn player_and_scoped_media_still_refuse_a_second_provider() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let accounts = Accounts::new(store.clone());
        accounts
            .set_primary(Provider::Quark, "quark-original")
            .unwrap();
        accounts.set_primary(Provider::Uc, "uc-original").unwrap();
        let scope = accounts.scope(Provider::Quark).unwrap();
        for scoped in [false, true] {
            let cancel = CancellationToken::new();
            let mut request = Request::new(
                &json!({"spiderClass":"com.github.catvod.spider.WangPan"}),
                5.0,
                &cancel,
            )
            .unwrap();
            if scoped {
                request.account_guard = Some((
                    accounts.clone(),
                    AccountScope::new(Provider::Quark, scope.clone()).unwrap(),
                ));
            } else {
                assert_eq!(
                    request.account_scope(Provider::Quark, &accounts).unwrap(),
                    scope
                );
            }
            let before = store.read("cloud-accounts", json!({})).unwrap();
            let error = request.account_scope(Provider::Uc, &accounts).unwrap_err();
            assert!(error.to_string().contains("原生媒体不能混用不同账号"));
            assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
        }
    }

    #[tokio::test]
    async fn scoped_callback_cannot_select_a_replacement_account_after_waiting_for_dispatch() {
        use axum::{Router, routing::any};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let router = Router::new().fallback(any({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::FORBIDDEN
                }
            }
        }));
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let accounts = crate::accounts::Accounts::new(store.clone());
        accounts
            .set_primary(crate::accounts::Provider::Ali, "first-account")
            .unwrap();
        let first = accounts.scope(crate::accounts::Provider::Ali).unwrap();
        let expected = AccountScope::new(crate::accounts::Provider::Ali, first).unwrap();
        let spiders = NativeSpiders::default();
        let site = json!({"spiderClass":"com.github.catvod.spider.Ali","native":{"baseUrl":base,"authBaseUrl":base,"openBaseUrl":base,"userBaseUrl":base}});
        let params = json!({"target":{"kind":"open","shareId":"share","fileId":"file"}});
        let cancel = CancellationToken::new();
        let dispatch = spiders.adapters.lock().await;
        let callback = spiders.call(
            &site,
            "media",
            &params,
            5.0,
            &cancel,
            CallContext {
                store: &store,
                account: Some(expected),
            },
        );
        tokio::pin!(callback);
        assert!(futures_util::poll!(callback.as_mut()).is_pending());
        accounts
            .set_primary(crate::accounts::Provider::Ali, "replacement-account")
            .unwrap();
        let before = store.read("cloud-accounts", json!({})).unwrap();
        drop(dispatch);
        let error = callback.await.unwrap_err();
        server.abort();
        assert!(error.to_string().contains("账号已清除或切换"));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
    }

    #[tokio::test]
    async fn player_without_an_original_scope_cannot_adopt_a_later_account() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let accounts = Accounts::new(store.clone());
        let spiders = NativeSpiders::default();
        let site = json!({"spiderClass":"com.github.catvod.spider.Ali"});
        let params = json!({"id":"share+file","flag":"阿里原画"});
        let cancel = CancellationToken::new();
        let dispatch = spiders.adapters.lock().await;
        let player = spiders.call(
            &site,
            "player",
            &params,
            5.0,
            &cancel,
            CallContext {
                store: &store,
                account: None,
            },
        );
        tokio::pin!(player);
        assert!(futures_util::poll!(player.as_mut()).is_pending());
        accounts
            .set_primary(Provider::Ali, "later-account")
            .unwrap();
        let before = store.read("cloud-accounts", json!({})).unwrap();
        drop(dispatch);
        assert!(
            player
                .await
                .unwrap_err()
                .to_string()
                .contains("账号已清除或切换")
        );
        assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
    }

    #[tokio::test]
    async fn anonymous_callback_cannot_adopt_an_account_created_while_dispatch_waits() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let accounts = Accounts::new(store.clone());
        let spiders = NativeSpiders::default();
        let site = json!({"spiderClass":"com.github.catvod.spider.Ali","native":{"baseUrl":"http://127.0.0.1:9/"}});
        let params = json!({"target":{"kind":"open","shareId":"share","fileId":"file"}});
        let cancel = CancellationToken::new();
        let dispatch = spiders.adapters.lock().await;
        let callback = spiders.call(
            &site,
            "media",
            &params,
            5.0,
            &cancel,
            CallContext {
                store: &store,
                account: Some(
                    AccountScope::from_playback(Provider::Ali, ANONYMOUS_ALI_SCOPE.to_owned())
                        .unwrap(),
                ),
            },
        );
        tokio::pin!(callback);
        assert!(futures_util::poll!(callback.as_mut()).is_pending());
        accounts
            .set_primary(Provider::Ali, "later-account")
            .unwrap();
        let before = store.read("cloud-accounts", json!({})).unwrap();
        drop(dispatch);
        assert!(
            callback
                .await
                .unwrap_err()
                .to_string()
                .contains("账号已清除或切换")
        );
        assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
    }

    #[tokio::test]
    async fn status_aware_native_requests_keep_error_bodies_bounded_and_default_requests_strict() {
        use axum::{Router, body::Body, http::Response, routing::post};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/auth",
                    post(|headers: axum::http::HeaderMap, body: String| async move {
                        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
                        assert_eq!(body, r#"{"refresh":"fixture"}"#);
                        Response::builder()
                            .status(401)
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(header::SET_COOKIE, "expired=1; HttpOnly")
                            .body(Body::from(r#"{"code":"AccessTokenInvalid"}"#))
                            .unwrap()
                    }),
                ),
            )
            .await
            .unwrap();
        });
        let site =
            json!({"spiderClass":"com.github.catvod.spider.SP360","native":{"baseUrl":origin}});
        let cancel = CancellationToken::new();
        let mut request = Request::new(&site, 2.0, &cancel).unwrap();
        let address = Url::parse(&format!("{origin}/auth")).unwrap();
        let body = Some((br#"{"refresh":"fixture"}"#.to_vec(), "application/json"));
        let (status, bytes, content_type) = request
            .send_bytes_status(
                address.clone(),
                &json!({}),
                reqwest::Method::POST,
                body.clone(),
                128,
            )
            .await
            .unwrap();
        assert_eq!(status, 401);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["code"],
            "AccessTokenInvalid"
        );
        assert_eq!(content_type, "application/json");
        assert_eq!(request.response_cookies, ["expired=1"]);
        let error = request
            .send_bytes(
                address.clone(),
                &json!({}),
                reqwest::Method::POST,
                body.clone(),
                128,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("HTTP 401"));
        assert!(
            request
                .send_bytes_status(address, &json!({}), reqwest::Method::POST, body, 4)
                .await
                .is_err()
        );
        assert_eq!(request.remaining, MAX_HTTP_REQUESTS - 3);
        server.abort();
    }

    #[tokio::test]
    async fn status_aware_requests_cannot_escape_cancellation_or_redirect_credential_scope() {
        use axum::{Router, body::Body, http::Response, routing::get};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let touched = Arc::new(AtomicUsize::new(0));
        let recorded = touched.clone();
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_url = format!("http://{}/private", target.local_addr().unwrap());
        let target_server = tokio::spawn(async move {
            axum::serve(
                target,
                Router::new().fallback(get(move || {
                    let touched = recorded.clone();
                    async move {
                        touched.fetch_add(1, Ordering::SeqCst);
                        "unexpected"
                    }
                })),
            )
            .await
            .unwrap();
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let redirect = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(get(move || {
                    let target = target_url.clone();
                    async move {
                        Response::builder()
                            .status(302)
                            .header(header::LOCATION, target)
                            .body(Body::empty())
                            .unwrap()
                    }
                })),
            )
            .await
            .unwrap();
        });
        let site = json!({"spiderClass":"com.github.catvod.spider.SP360","native":{"baseUrl":origin},"header":{"Cookie":"private"}});
        let cancel = CancellationToken::new();
        let mut request = Request::new(&site, 2.0, &cancel).unwrap();
        let address = Url::parse(&origin).unwrap();
        assert!(
            request
                .send_bytes_status(address.clone(), &json!({}), reqwest::Method::GET, None, 128)
                .await
                .unwrap_err()
                .to_string()
                .contains("跨域重定向")
        );
        assert_eq!(touched.load(Ordering::SeqCst), 0);
        cancel.cancel();
        assert!(
            request
                .send_bytes_status(address, &json!({}), reqwest::Method::GET, None, 128)
                .await
                .unwrap_err()
                .to_string()
                .contains("取消")
        );
        assert_eq!(touched.load(Ordering::SeqCst), 0);
        redirect.abort();
        target_server.abort();
    }

    #[test]
    fn czsapp_manifest_only_declares_default_source_domains() {
        let site = json!({"spiderClass": "com.github.catvod.spider.Czsapp"});
        assert!(native_supported(&site));
        let manifest = native_manifest(&site).unwrap();
        assert_eq!(manifest["id"], "czsapp");
        assert_eq!(manifest["domains"], json!(["czspp.com", "www.czys.top"]));
    }

    #[test]
    fn request_redirect_aliases_require_the_exact_ikanbot_kind() {
        let cancel = CancellationToken::new();
        let from = Url::parse("https://v.aikanbot.com/path").unwrap();
        let same_origin = from.join("/next").unwrap();
        let aliases = [
            "https://v.ikanbot.com/next",
            "https://www2.ikanbot.com/next",
            "https://www.aikanbot.vip/next",
        ];
        for (spider_class, allow_aliases) in [
            ("com.github.catvod.spider.Ikanbot", true),
            ("com.github.catvod.spider.Czsapp", false),
            ("com.github.catvod.spider.SP360", false),
            ("com.github.catvod.spider.IkanbotClone", false),
            ("Ikanbot", false),
        ] {
            let site = json!({
                "spiderClass": spider_class,
                "native": {"baseUrl": from.as_str()}
            });
            let request = Request::new(&site, 5.0, &cancel).unwrap();
            assert!(request.allows_redirect(&from, &same_origin));
            for target in aliases {
                assert_eq!(
                    request.allows_redirect(&from, &Url::parse(target).unwrap()),
                    allow_aliases,
                    "{spider_class}: {target}"
                );
            }
            for target in [
                "https://www.aikanbot.vip.evil.invalid/",
                "https://www.aikanbot.vip:444/",
                "http://www.aikanbot.vip/",
            ] {
                assert!(
                    !request.allows_redirect(&from, &Url::parse(target).unwrap()),
                    "{spider_class}: {target}"
                );
            }
        }
    }

    #[test]
    fn ikanbot_aliases_do_not_authorize_other_hosts_ports_or_http_downgrades() {
        let from = Url::parse("https://v.aikanbot.com/path").unwrap();
        assert!(same_source_origin(
            &from,
            &Url::parse("https://www.aikanbot.vip/path").unwrap()
        ));
        for target in [
            "https://www.aikanbot.vip.evil.invalid/",
            "https://www.aikanbot.vip:444/",
            "http://www.aikanbot.vip/",
        ] {
            assert!(!same_source_origin(&from, &Url::parse(target).unwrap()));
        }
        let headers=header_map(&json!({"User-Agent":"native-test","Authorization":"fixture","Cookie":"fixture","X-Private":"fixture"})).unwrap();
        let public = public_headers(&headers);
        assert_eq!(public.len(), 1);
        assert_eq!(public[header::USER_AGENT], "native-test");
    }
}
