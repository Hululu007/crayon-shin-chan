// Independently translated from the installed exact GuaziTY DEX.
// Cached artifact SHA-256: e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use std::time::{SystemTime, UNIX_EPOCH};
pub(super) const DEFAULT_ROOT: &str = "https://api.46d5umpk.com";
const KEY: &[u8; 16] = b"KANGEQIU@8868!~.";
const IV: &[u8; 16] = b"0200010900030207";
const MEDIA_REFERER: &str = "http://WJiZxLXA2.com/";
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const TOKEN: &str = "guazity:";
pub(super) struct GuaziTY {
    base: Url,
}
impl GuaziTY {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            base: base_url(site, "baseUrl", DEFAULT_ROOT)?,
        })
    }
    fn field(raw: &str) -> Result<String> {
        if raw.len() > MAX_FIELD || raw.chars().any(char::is_control) {
            bail!("GuaziTY 字段无效或超过预算");
        }
        Ok(raw.to_owned())
    }
    fn required(row: &Value, name: &str) -> Result<String> {
        Self::field(row[name].as_str().context("GuaziTY 响应缺少字符串字段")?)
    }
    fn integer(row: &Value, name: &str) -> Result<i64> {
        row[name]
            .as_i64()
            .or_else(|| row[name].as_str().and_then(|s| s.parse().ok()))
            .context("GuaziTY 响应缺少有效整数")
    }
    fn id(raw: &str) -> Result<&str> {
        if raw.is_empty() || raw.len() > 20 || !raw.bytes().all(|b| b.is_ascii_digit()) {
            bail!("GuaziTY 比赛 ID 无效");
        }
        Ok(raw)
    }
    fn label(raw: &str) -> String {
        raw.replace('#', "＃").replace('$', "＄")
    }
    fn media(raw: &str) -> Result<String> {
        Self::field(raw)?;
        http_media(raw)
    }
    fn headers() -> Value {
        json!({"User-Agent":"okhttp/3.12.0","content-type":"application/x-www-form-urlencoded","user-platform":"null","client-version":"3.0.1.1","client-channel":"","token":""})
    }
    fn encrypt(plain: &str) -> String {
        STANDARD.encode(
            cbc::Encryptor::<aes::Aes128>::new(KEY.into(), IV.into())
                .encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes()),
        )
    }
    fn decrypt(raw: &str) -> Result<Value> {
        let compact = raw
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>();
        let cipher = STANDARD
            .decode(compact)
            .context("GuaziTY data 不是合法 Base64")?;
        let plain = cbc::Decryptor::<aes::Aes128>::new(KEY.into(), IV.into())
            .decrypt_padded_vec_mut::<Pkcs7>(&cipher)
            .map_err(|_| anyhow::anyhow!("GuaziTY AES-CBC 数据无效"))?;
        serde_json::from_slice(&plain).context("GuaziTY 解密数据不是合法 JSON")
    }
    async fn api(&self, path: &str, plain: &str, request: &mut Request<'_>) -> Result<Value> {
        let address = self.base.join(path).context("GuaziTY 接口地址无效")?;
        let response = request
            .post_form(
                address,
                &Self::headers(),
                &[("parameter".to_owned(), Self::encrypt(plain))],
            )
            .await?;
        Self::decrypt(
            response["data"]
                .as_str()
                .context("GuaziTY 响应缺少加密 data")?,
        )
    }
    fn home() -> Value {
        json!({"class":[{"type_id":"hot","type_name":"热门"},{"type_id":"nba","type_name":"NBA"},{"type_id":"football","type_name":"足球"},{"type_id":"basketball","type_name":"篮球"}],"filters":{}})
    }
    fn teams(row: &Value) -> Result<(String, String)> {
        let home = Self::required(&row["home"], "name")?;
        let away = Self::required(&row["visiting"], "name")?;
        if home.is_empty() || away.is_empty() {
            bail!("GuaziTY 比赛缺少队名");
        }
        let pic = Self::required(&row["home"], "logo")?;
        let pic = if pic.is_empty() {
            pic
        } else {
            Self::media(&pic)?
        };
        Ok((format!("{home} vs {away}"), pic))
    }
    fn score(row: &Value, mut remark: String) -> Result<String> {
        let home = Self::integer(&row["home"], "score")?;
        let away = Self::integer(&row["visiting"], "score")?;
        if home > 0 || away > 0 {
            remark.push_str(&format!(" 比分 {home}-{away}"));
        }
        Self::field(&remark)
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            return Ok(json!({"list":[]}));
        }
        let tid = Self::field(&s(params, "tid"))?;
        let plain = match tid.as_str() {
            "nba" => r#"{"frame":"0","hot":"0","tag":"37","type":"0"}"#,
            "football" => r#"{"frame":"0","hot":"0","tag":"0","type":"1"}"#,
            "basketball" => r#"{"frame":"0","hot":"0","tag":"0","type":"2"}"#,
            _ => r#"{"frame":"0","hot":"1","tag":"0","type":"0"}"#,
        };
        let value = self
            .api("gz/live/sports?parameter=key", plain, request)
            .await?;
        let rows = value.as_array().context("GuaziTY 比赛数据必须为数组")?;
        if rows.len() > MAX_ITEMS {
            bail!("GuaziTY 比赛数量超过预算");
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let oldest = i128::try_from(now).context("GuaziTY 系统时间无效")? - 86_400_000;
        let mut list = Vec::new();
        for row in rows {
            let time = Self::integer(row, "match_time")?;
            if i128::from(time) * 1000 < oldest {
                continue;
            }
            if Self::integer(row, "m_status")? >= 2 {
                continue;
            }
            let id = Self::integer(row, "mid")?.to_string();
            Self::id(&id)?;
            let (name, pic) = Self::teams(row)?;
            let event = Self::required(row, "event_name")?;
            let status = Self::required(row, "match_status_info")?;
            let date = calendar::local_time(time)?;
            let remark = Self::score(row, format!("{event} {date} {status}"))?;
            list.push(json!({"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_remarks":remark}));
        }
        Ok(json!({"page":1,"pagecount":1,"limit":0,"total":list.len(),"list":list}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        Self::id(&id)?;
        let plain = serde_json::to_string(&json!({"mid":id}))?;
        let row = self
            .api("gz/live/detail?parameter=key", &plain, request)
            .await?;
        if !row.is_object() {
            bail!("GuaziTY 详情数据必须为对象");
        }
        let (name, pic) = Self::teams(&row)?;
        let remark = Self::score(&row, Self::required(&row, "match_status_info")?)?;
        let lines = row["live_line"]
            .as_array()
            .context("GuaziTY 详情缺少直播线路")?;
        if lines.is_empty() || lines.len() > MAX_ITEMS {
            bail!("GuaziTY 直播线路为空或超过预算");
        }
        let mut episodes = Vec::new();
        for line in lines {
            let name = Self::required(line, "name")?;
            if name.is_empty() {
                bail!("GuaziTY 直播线路名称为空");
            }
            let media = Self::media(&Self::required(line, "m3u8")?)?;
            let token = format!("{TOKEN}{}", URL_SAFE_NO_PAD.encode(media));
            episodes.push(format!("{}${}", Self::label(&name), token));
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_remarks":remark,"vod_play_from":"瓜子体育","vod_play_url":episodes.join("#")}]}),
        )
    }
    fn player(params: &Value) -> Result<Value> {
        let id = s(params, "id");
        let media = if let Some(encoded) = id.strip_prefix(TOKEN) {
            if encoded.len() > 24 * 1024 {
                bail!("GuaziTY 播放标识超过预算");
            }
            let bytes = URL_SAFE_NO_PAD
                .decode(encoded)
                .context("GuaziTY 播放标识编码无效")?;
            String::from_utf8(bytes).context("GuaziTY 播放标识不是 UTF-8")?
        } else {
            id
        };
        let media = Self::media(&media)?;
        Ok(
            json!({"parse":0,"url":media,"header":{"User-Agent":"Lavf/57.83.100","Referer":MEDIA_REFERER}}),
        )
    }
}
impl SourceAdapter for GuaziTY {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => Ok(Self::home()),
                "category" => self.category(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => Self::player(params),
                _ => bail!("GuaziTY 不支持 {method} 能力"),
            }
        })
    }
}
// Match the installed formatter's device-local zone, including daylight saving.
mod calendar {
    use super::*;
    #[cfg(windows)]
    #[repr(C)]
    #[derive(Default)]
    struct SystemTimeFields {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millisecond: u16,
    }
    #[cfg(windows)]
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[cfg(windows)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FileTimeToSystemTime(file: *const FileTime, time: *mut SystemTimeFields) -> i32;
        fn SystemTimeToTzSpecificLocalTimeEx(
            zone: *const std::ffi::c_void,
            utc: *const SystemTimeFields,
            local: *mut SystemTimeFields,
        ) -> i32;
    }
    #[cfg(windows)]
    fn utc_fields(seconds: i64) -> Result<SystemTimeFields> {
        let seconds = u64::try_from(seconds).context("GuaziTY 比赛时间早于 Unix 纪元")?;
        if seconds > 253402300799 {
            bail!("GuaziTY 比赛时间超过日期范围");
        }
        let ticks = seconds
            .checked_add(11_644_473_600)
            .and_then(|v| v.checked_mul(10_000_000))
            .context("GuaziTY 日期计算溢出")?;
        let file = FileTime {
            low: ticks as u32,
            high: (ticks >> 32) as u32,
        };
        let mut utc = SystemTimeFields::default();
        // Both pointers address initialized, aligned repr(C) storage for this call.
        if unsafe { FileTimeToSystemTime(&file, &mut utc) } == 0 {
            bail!("GuaziTY 系统 UTC 日期转换失败");
        }
        Ok(utc)
    }
    #[cfg(windows)]
    pub(super) fn local_time(seconds: i64) -> Result<String> {
        let utc = utc_fields(seconds)?;
        let mut local = SystemTimeFields::default();
        // A null zone selects the current Windows dynamic zone; no pointer escapes.
        if unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) } == 0 {
            bail!("GuaziTY 系统本地日期转换失败");
        }
        Ok(format!(
            "{:02}-{:02} {:02}:{:02}",
            local.month, local.day, local.hour, local.minute
        ))
    }
    #[cfg(all(unix, target_pointer_width = "64"))]
    pub(super) fn local_time(seconds: i64) -> Result<String> {
        #[repr(C)]
        struct LocalTime {
            second: i32,
            minute: i32,
            hour: i32,
            day: i32,
            month: i32,
            year: i32,
            weekday: i32,
            yearday: i32,
            is_dst: i32,
            offset: std::ffi::c_long,
            zone: *const std::ffi::c_char,
        }
        unsafe extern "C" {
            fn localtime_r(timer: *const i64, result: *mut LocalTime) -> *mut LocalTime;
        }
        if !(0..=253402300799).contains(&seconds) {
            bail!("GuaziTY 比赛时间超过日期范围");
        }
        let mut local = LocalTime {
            second: 0,
            minute: 0,
            hour: 0,
            day: 0,
            month: 0,
            year: 0,
            weekday: 0,
            yearday: 0,
            is_dst: 0,
            offset: 0,
            zone: std::ptr::null(),
        };
        // The 64-bit Unix time_t and native struct tm storage outlive the call.
        if unsafe { localtime_r(&seconds, &mut local) }.is_null() {
            bail!("GuaziTY 系统本地日期转换失败");
        }
        Ok(format!(
            "{:02}-{:02} {:02}:{:02}",
            local.month + 1,
            local.day,
            local.hour,
            local.minute
        ))
    }
    #[cfg(not(any(windows, all(unix, target_pointer_width = "64"))))]
    pub(super) fn local_time(_seconds: i64) -> Result<String> {
        bail!("GuaziTY 当前平台尚无本地时区实现")
    }
    #[cfg(all(test, windows))]
    mod tests {
        use super::*;
        #[test]
        fn utc_conversion_handles_epoch_leap_days_and_midnight() {
            for (seconds, expected) in [
                (0, (1970, 1, 1, 0, 0)),
                (951782400, (2000, 2, 29, 0, 0)),
                (1709251199, (2024, 2, 29, 23, 59)),
                (1709251200, (2024, 3, 1, 0, 0)),
            ] {
                let value = utc_fields(seconds).unwrap();
                assert_eq!(
                    (value.year, value.month, value.day, value.hour, value.minute),
                    expected
                );
            }
            assert!(utc_fields(-1).is_err());
            assert!(utc_fields(253402300800).is_err());
        }
        #[test]
        fn local_conversion_returns_month_day_hour_and_minute() {
            assert!(
                regex::Regex::new(r"^\d{2}-\d{2} \d{2}:\d{2}$")
                    .unwrap()
                    .is_match(&local_time(1709251199).unwrap())
            );
        }
    }
}
