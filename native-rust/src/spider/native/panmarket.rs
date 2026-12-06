// Static protocol translation of PanMarket / FeimaoPack in archive SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// Packages are inspected as data. No downloaded APK, executable or JAR is run.
use super::*;
use crate::{
    accounts::{Accounts, Provider},
    storage::Store,
};
use icu_collator::{Collator, CollatorBorrowed};
use quark_uc::{CloudCatalogEntry, QuarkUc};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::Mutex as StdMutex,
};

const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const MAX_DOWNLOAD: u64 = 4 * 1024 * 1024 * 1024;
const MAX_EXPANDED: u64 = 8 * 1024 * 1024 * 1024;
const MAX_MANIFEST: u64 = 4 * 1024 * 1024;
const FOLDER_ICON: &str = "https://img.icons8.com/fluency/96/folder-invoices.png";
const FILE_ICON: &str = "https://img.icons8.com/fluency/96/file.png";
const APK_ICON: &str = "https://img.icons8.com/fluency/96/android-os.png";

#[derive(Clone)]
struct Directory {
    provider: String,
    share: String,
    parent: String,
    name: String,
}
#[derive(Clone)]
struct Listed {
    entry: CloudCatalogEntry,
    scope: String,
}
struct MarketState {
    initialized: bool,
    sort: String,
    categories: Vec<Directory>,
    files: HashMap<(String, String, String), Listed>,
}
#[derive(Clone)]
struct Job {
    id: String,
    name: String,
    status: String,
    bytes: u64,
    total: Option<u64>,
    stored_name: Option<String>,
    cancel: CancellationToken,
}
impl Job {
    fn value(&self) -> Value {
        json!({"id":self.id,"name":self.name,"status":self.status,"bytes":self.bytes,"total":self.total,"storedName":self.stored_name})
    }
}
struct JobGuard<'a> {
    jobs: &'a StdMutex<Vec<Job>>,
    id: String,
    cancel: CancellationToken,
    finished: bool,
}
impl JobGuard<'_> {
    fn update(&self, status: &str, bytes: u64, total: Option<u64>, stored_name: Option<String>) {
        if let Ok(mut jobs) = self.jobs.lock()
            && let Some(job) = jobs.iter_mut().find(|job| job.id == self.id)
        {
            job.status = status.into();
            job.bytes = bytes;
            job.total = total;
            job.stored_name = stored_name;
        }
    }
}
impl Drop for JobGuard<'_> {
    fn drop(&mut self) {
        self.cancel.cancel();
        if !self.finished
            && let Ok(mut jobs) = self.jobs.lock()
            && let Some(job) = jobs.iter_mut().find(|job| job.id == self.id)
        {
            job.status = "cancelled".into();
        }
    }
}
// This guard also runs when the host drops a timed-out adapter future.
struct PartFile {
    path: PathBuf,
    file: Option<File>,
}
impl PartFile {
    fn file(&mut self) -> Result<&mut File> {
        self.file.as_mut().context("下载临时文件已关闭")
    }
}
impl Drop for PartFile {
    fn drop(&mut self) {
        drop(self.file.take());
        if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(super) struct PanMarket {
    ext: Value,
    store: Arc<Store>,
    accounts: Accounts,
    cloud: Arc<QuarkUc>,
    state: Mutex<MarketState>,
    jobs: StdMutex<Vec<Job>>,
    download_lock: Mutex<()>,
    download_client: Client,
    name_collator: CollatorBorrowed<'static>,
}
impl PanMarket {
    pub fn new(site: &Value, store: Arc<Store>, cloud: Arc<QuarkUc>) -> Result<Self> {
        let ext = site.get("ext").cloned().unwrap_or(Value::Null);
        anyhow::ensure!(
            ext.to_string().len() <= 64 * 1024,
            "PanMarket ext 超过大小上限"
        );
        let saved = store.read("panmarket", json!({}))?;
        let sort = if saved["panmarket_sort"] == "asc" {
            "asc"
        } else {
            "desc"
        }
        .into();
        Ok(Self {
            ext,
            accounts: Accounts::new(store.clone()),
            store,
            cloud,
            state: Mutex::new(MarketState {
                initialized: false,
                sort,
                categories: Vec::new(),
                files: HashMap::new(),
            }),
            jobs: StdMutex::new(Vec::new()),
            download_lock: Mutex::new(()),
            download_client: Client::builder()
                .user_agent(DEFAULT_UA)
                .connect_timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .no_gzip()
                .no_brotli()
                .build()?,
            // The Android archive uses the device Collator; the Chinese desktop
            // locale keeps its pinyin ordering instead of Unicode code-point order.
            // https://docs.rs/icu_collator/2.4.0/icu_collator/struct.Collator.html#method.try_new
            name_collator: Collator::try_new(
                icu_locale_core::locale!("zh-CN-u-co-pinyin").into(),
                Default::default(),
            )
            .map_err(|_| anyhow::anyhow!("PanMarket 中文名称排序数据不可用"))?,
        })
    }
    async fn initialize(&self, request: &mut Request<'_>) -> Result<()> {
        let mut state = self.state.lock().await;
        if state.initialized {
            return Ok(());
        }
        let ext = match &self.ext {
            Value::Null => json!({}),
            Value::Object(_) => self.ext.clone(),
            Value::String(raw) if raw.trim().is_empty() => json!({}),
            Value::String(raw) if raw.trim_start().starts_with('{') => {
                serde_json::from_str(raw).context("PanMarket ext JSON 无效")?
            }
            Value::String(raw) => {
                let address = Url::parse(raw.trim()).context("PanMarket ext 地址无效")?;
                validate_url(&address)?;
                let old = std::mem::replace(&mut request.headers, json!({}));
                let result = request.json(address, &json!({})).await;
                request.headers = old;
                result?
            }
            _ => bail!("PanMarket ext 必须为 JSON 对象或配置地址"),
        };
        anyhow::ensure!(ext.is_object(), "PanMarket ext 必须为 JSON 对象");
        if let Some(sort) = ext["sort"]
            .as_str()
            .filter(|v| matches!(*v, "asc" | "desc"))
        {
            state.sort = sort.into();
        }
        let mut parsed_categories = Vec::new();
        if let Some(categories) = ext.get("categories").filter(|v| !v.is_null()) {
            let categories = categories
                .as_array()
                .context("PanMarket categories 必须为数组")?;
            anyhow::ensure!(categories.len() <= MAX_ITEMS, "PanMarket 分类超过数量上限");
            for row in categories {
                let name = s(row, "name");
                let url = s(row, "url");
                if name.trim().is_empty() || url.trim().is_empty() {
                    continue;
                }
                check_text(&name)?;
                if let Some(category) = category_link(&url, &name)? {
                    parsed_categories.push(category);
                }
            }
        }
        state.categories = parsed_categories;
        state.initialized = true;
        Ok(())
    }
    async fn home(&self) -> Value {
        let state = self.state.lock().await;
        let mut values = vec![
            json!({"n":"倒序","v":"desc"}),
            json!({"n":"正序","v":"asc"}),
        ];
        if state.sort == "asc" {
            values.reverse();
        }
        json!({"class":[{"type_id":"recommend","type_name":"推荐应用"}],"filters":{"recommend":[{"key":"sort","name":"排序","value":values}]}})
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = params["tid"].as_str().context("PanMarket 分类缺少 tid")?;
        check_text(tid)?;
        let sort = {
            let mut state = self.state.lock().await;
            if let Some(sort) = params["extend"]["sort"]
                .as_str()
                .filter(|v| matches!(*v, "asc" | "desc"))
            {
                self.store.update("panmarket", json!({}), |value| {
                    anyhow::ensure!(value.is_object(), "PanMarket 本地设置无效");
                    value["panmarket_sort"] = json!(sort);
                    Ok(())
                })?;
                state.sort = sort.into();
            }
            state.sort.clone()
        };
        if matches!(tid, "recommend" | "market") {
            let mut rows = self.state.lock().await.categories.clone();
            rows.sort_by(|a, b| name_order(&self.name_collator, &a.name, &b.name, &sort));
            return Ok(page(
                rows.iter()
                    .map(|row| directory_card(row, "网盘分享"))
                    .collect(),
            ));
        }
        if !tid.starts_with("dir|") {
            return Ok(page(Vec::new()));
        }
        let dir = parse_directory(tid)?;
        let provider = provider(&dir.provider)?;
        let scope = self.accounts.scope(provider)?;
        let mut entries = self
            .cloud
            .catalog(&dir.provider, &dir.share, &dir.parent, request)
            .await?;
        anyhow::ensure!(entries.len() <= MAX_ITEMS, "PanMarket 目录超过数量上限");
        anyhow::ensure!(
            self.accounts.matches_scope(provider, &scope)?,
            "PanMarket 账号已变更，请重新进入目录"
        );
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| name_order(&self.name_collator, &a.name, &b.name, &sort))
        });
        let mut state = self.state.lock().await;
        anyhow::ensure!(
            state.files.len().saturating_add(entries.len()) <= MAX_ITEMS * 2,
            "PanMarket 文件缓存超过预算"
        );
        let mut items = Vec::with_capacity(entries.len());
        for entry in entries {
            check_id(&entry.id)?;
            check_text(&entry.name)?;
            check_text(&entry.remarks)?;
            check_text(&entry.token)?;
            anyhow::ensure!(!entry.token.contains('|'), "PanMarket 文件令牌含无效分隔符");
            if entry.is_dir {
                items.push(directory_card(
                    &Directory {
                        provider: dir.provider.clone(),
                        share: dir.share.clone(),
                        parent: entry.id,
                        name: entry.name,
                    },
                    "文件夹 · 点击进入",
                ));
            } else {
                let id = download_id(&dir.provider, &dir.share, &entry);
                let mut row = card(
                    &id,
                    &entry.name,
                    if is_apk(&entry.name) {
                        APK_ICON
                    } else {
                        FILE_ICON
                    },
                );
                let kind = file_type(&entry.name);
                row["vod_remarks"] = json!(if entry.remarks.is_empty() {
                    kind.clone()
                } else {
                    format!("{kind} · {}", entry.remarks)
                });
                row["fileType"] = json!(kind);
                row["size"] = json!(entry.size);
                row["action"] = json!("download");
                row["installSupported"] = json!(false);
                if is_feimao(&entry.name) {
                    row["version"] = json!(filename_version(&entry.name));
                    row["installedVersion"] = Value::Null;
                }
                items.push(row);
                state.files.insert(
                    (dir.provider.clone(), dir.share.clone(), entry.id.clone()),
                    Listed {
                        entry,
                        scope: scope.clone(),
                    },
                );
            }
        }
        Ok(page(items))
    }
    async fn detail(&self, params: &Value) -> Result<Value> {
        let id = params["ids"]
            .as_array()
            .filter(|ids| ids.len() == 1)
            .and_then(|ids| ids[0].as_str())
            .or_else(|| params["id"].as_str())
            .context("PanMarket 详情需要一个文件 ID")?;
        let parts = parse_download(id)?;
        let name = decode(parts[5])?;
        let mut row = card(id, &name, if is_apk(&name) { APK_ICON } else { FILE_ICON });
        row["type_name"] = json!("网盘文件");
        row["vod_content"] = json!("网盘市场文件请直接在列表中点击下载");
        row["fileType"] = json!(file_type(&name));
        row["installSupported"] = json!(false);
        Ok(json!({"list":[row]}))
    }
    fn jobs(&self) -> Result<Value> {
        Ok(
            json!({"list":self.jobs.lock().map_err(|_|anyhow::anyhow!("PanMarket 下载状态锁异常"))?.iter().map(Job::value).collect::<Vec<_>>()}),
        )
    }
    fn cancel_job(&self, id: &str) -> Result<Value> {
        anyhow::ensure!(
            uuid::Uuid::parse_str(id).is_ok_and(|v| v.to_string() == id),
            "PanMarket 下载 ID 无效"
        );
        let jobs = self
            .jobs
            .lock()
            .map_err(|_| anyhow::anyhow!("PanMarket 下载状态锁异常"))?;
        let job = jobs
            .iter()
            .find(|job| job.id == id)
            .context("PanMarket 下载记录不存在")?;
        let cancelled = matches!(job.status.as_str(), "waiting" | "downloading" | "verifying");
        if cancelled {
            job.cancel.cancel();
        }
        Ok(json!({"ok":true,"id":id,"cancelled":cancelled}))
    }
    async fn action(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let object = params.as_object().context("PanMarket 动作参数必须为对象")?;
        anyhow::ensure!(
            object.keys().all(|k| matches!(k.as_str(), "action" | "id")),
            "PanMarket 动作参数含未知字段"
        );
        let action = params["action"]
            .as_str()
            .or_else(|| params["id"].as_str())
            .context("PanMarket 动作缺少 ID")?;
        check_text(action)?;
        anyhow::ensure!(
            params["action"].is_null()
                || params["id"].is_null()
                || params["action"] == params["id"],
            "PanMarket 动作 ID 不一致"
        );
        if action == "downloads" {
            return self.jobs();
        }
        if let Some(id) = action.strip_prefix("cancelDownload|") {
            return self.cancel_job(id);
        }
        let parts = parse_download(action)?;
        let key = (
            parts[1].to_owned(),
            parts[2].to_owned(),
            parts[3].to_owned(),
        );
        let listed = self
            .state
            .lock()
            .await
            .files
            .get(&key)
            .cloned()
            .context("PanMarket 文件未在当前实例列举，请重新进入目录")?;
        let provider = provider(parts[1])?;
        anyhow::ensure!(
            self.accounts.matches_scope(provider, &listed.scope)?,
            "PanMarket 账号已变更，请重新进入目录"
        );
        anyhow::ensure!(
            self.accounts.credentials(provider)?[provider.primary_field()]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "请先在设置中心登录{}",
            provider.label()
        );
        let id = uuid::Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        {
            let mut jobs = self
                .jobs
                .lock()
                .map_err(|_| anyhow::anyhow!("PanMarket 下载状态锁异常"))?;
            if jobs.len() >= 32 {
                let index = jobs
                    .iter()
                    .position(|job| {
                        !matches!(job.status.as_str(), "waiting" | "downloading" | "verifying")
                    })
                    .context("PanMarket 下载队列已满")?;
                jobs.remove(index);
            }
            jobs.push(Job {
                id: id.clone(),
                name: listed.entry.name.clone(),
                status: "waiting".into(),
                bytes: 0,
                total: listed.entry.size,
                stored_name: None,
                cancel: cancel.clone(),
            });
        }
        let mut job = JobGuard {
            jobs: &self.jobs,
            id: id.clone(),
            cancel,
            finished: false,
        };
        let result=async {
            let _lock=tokio::select!{biased; _=request.cancel.cancelled()=>bail!("请求已取消"),_=job.cancel.cancelled()=>bail!("下载已取消"),lock=self.download_lock.lock()=>lock};
            let dir=download_directory(&self.store.root)?;
            let extension=extension(&listed.entry.name);
            let stored_name=if extension.is_empty(){id.clone()}else{format!("{id}.{extension}")};
            let final_path=dir.join(&stored_name);
            let part_path=dir.join(format!("{id}.download.part"));
            let mut part=PartFile{file:Some(OpenOptions::new().create_new(true).read(true).write(true).open(&part_path).context("无法创建 PanMarket 下载临时文件")?),path:part_path};
            let mut complete=None;
            for refresh in [false,true] {
                check_cancel(request,&job)?;
                anyhow::ensure!(self.accounts.matches_scope(provider,&listed.scope)?,"PanMarket 下载账号已变更");
                part.file()?.set_len(0)?; part.file()?.seek(SeekFrom::Start(0))?;
                let download=tokio::select! {
                    biased;
                    _=job.cancel.cancelled()=>bail!("下载已取消"),
                    download=self.cloud.catalog_download(parts[1],parts[2],parts[3],refresh,request)=>download,
                };
                let attempt=match download {
                    Ok(download)=>self.download(&download,&listed.entry,&mut part,&job,request).await,
                    Err(error)=>Err(error),
                };
                match attempt {
                    Ok(value)=>{complete=Some(value);break;}
                    Err(_) if !refresh=>{check_cancel(request,&job)?;}
                    Err(_)=>bail!("PanMarket 下载或文件校验失败；已重新获取一次下载地址"),
                }
            }
            let mut result=complete.context("PanMarket 下载没有完成")?;
            check_cancel(request,&job)?;
            publish_download(&self.accounts,provider,&listed.scope,&mut part,&final_path,[request.cancel,&job.cancel])?;
            result["id"]=json!(id); result["storedName"]=json!(stored_name); result["name"]=json!(listed.entry.name);
            result["installSupported"]=json!(false); result["executed"]=json!(false);
            job.update("completed",result["size"].as_u64().unwrap_or(0),result["size"].as_u64(),Some(stored_name));
            Ok(json!({"ok":true,"status":"completed","download":result}))
        }.await;
        if result.is_err() {
            let status = if request.cancel.is_cancelled() || job.cancel.is_cancelled() {
                "cancelled"
            } else {
                "failed"
            };
            if let Ok(mut jobs) = self.jobs.lock()
                && let Some(row) = jobs.iter_mut().find(|row| row.id == id)
            {
                row.status = status.into();
            }
        }
        job.finished = true;
        result
    }
    async fn download(
        &self,
        download: &Value,
        entry: &CloudCatalogEntry,
        part: &mut PartFile,
        job: &JobGuard<'_>,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let address = Url::parse(download["url"].as_str().context("PanMarket 下载地址缺失")?)
            .context("PanMarket 下载地址无效")?;
        validate_url(&address)?;
        let headers = header_map(&download["headers"])?;
        anyhow::ensure!(
            !headers.contains_key(header::PROXY_AUTHORIZATION),
            "PanMarket 下载头无效"
        );
        let mut received = 0;
        let mut total = entry.size;
        anyhow::ensure!(
            total.is_none_or(|n| n <= MAX_DOWNLOAD),
            "PanMarket 下载超过体积上限"
        );
        let mut finished = false;
        for _ in 0..3 {
            check_cancel(request, job)?;
            let response = download_response(
                &self.download_client,
                address.clone(),
                &headers,
                received,
                job,
                request,
            )
            .await?;
            let status = response.status();
            anyhow::ensure!(
                matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT),
                "PanMarket 下载 HTTP {}",
                status.as_u16()
            );
            if status == StatusCode::OK && received > 0 {
                received = 0;
                part.file()?.set_len(0)?;
                part.file()?.seek(SeekFrom::Start(0))?;
            }
            let length = response
                .headers()
                .get(header::CONTENT_LENGTH)
                .map(|v| {
                    v.to_str()
                        .ok()
                        .and_then(|v| v.parse::<u64>().ok())
                        .context("PanMarket Content-Length 无效")
                })
                .transpose()?;
            anyhow::ensure!(
                response
                    .headers()
                    .get(header::CONTENT_ENCODING)
                    .is_none_or(|v| v == "identity"),
                "PanMarket 拒绝编码后的下载实体"
            );
            let (range_total, response_length) = if status == StatusCode::PARTIAL_CONTENT {
                let raw = response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .context("PanMarket 续传响应缺少 Content-Range")?;
                let (start, end, total) = content_range(raw)?;
                anyhow::ensure!(
                    start == received && length.is_none_or(|n| n == end - start + 1),
                    "PanMarket 续传范围不一致"
                );
                (Some(total), Some(end - start + 1))
            } else {
                (length, length)
            };
            if let Some(size) = range_total {
                anyhow::ensure!(
                    size <= MAX_DOWNLOAD && total.is_none_or(|known| known == size),
                    "PanMarket 文件大小与目录或 HTTP 声明不一致"
                );
                total = Some(size);
            }
            let start = received;
            let mut stream = response.bytes_stream();
            let mut broken = false;
            while let Some(chunk) = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),_=job.cancel.cancelled()=>bail!("下载已取消"),chunk=stream.next()=>chunk}
            {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(_) => {
                        broken = true;
                        break;
                    }
                };
                received = received
                    .checked_add(chunk.len() as u64)
                    .context("PanMarket 下载计数溢出")?;
                anyhow::ensure!(
                    received <= MAX_DOWNLOAD
                        && total.is_none_or(|n| received <= n)
                        && response_length.is_none_or(|n| received - start <= n),
                    "PanMarket 下载超过声明长度或体积上限"
                );
                part.file()?
                    .write_all(&chunk)
                    .context("写入 PanMarket 下载文件失败")?;
                job.update("downloading", received, total, None);
            }
            anyhow::ensure!(
                broken || response_length.is_none_or(|n| received - start == n),
                "PanMarket HTTP 响应分段长度不一致"
            );
            if !broken && total.is_none_or(|n| received == n) {
                finished = true;
                break;
            }
        }
        anyhow::ensure!(finished, "PanMarket 下载不完整");
        check_cancel(request, job)?;
        job.update("verifying", received, total, None);
        part.file()?.flush()?;
        part.file()?.seek(SeekFrom::Start(0))?;
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            check_cancel(request, job)?;
            let size = part.file()?.read(&mut buffer)?;
            if size == 0 {
                break;
            }
            hasher.update(&buffer[..size]);
        }
        let sha256 = format!("{:x}", hasher.finalize());
        part.file()?.seek(SeekFrom::Start(0))?;
        let mut result = validate_archive(part.file()?, &entry.name, &job.cancel, request.cancel)?;
        result["size"] = json!(received);
        result["sha256"] = json!(sha256);
        result["lengthKnown"] = json!(total.is_some());
        Ok(result)
    }
}
impl SourceAdapter for PanMarket {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            self.initialize(request).await?;
            match method {
                "home" => Ok(self.home().await),
                "category" => self.category(params, request).await,
                "detail" => self.detail(params).await,
                "action" => self.action(params, request).await,
                "player" => bail!("网盘市场文件请直接在列表中点击下载"),
                _ => bail!("PanMarket 没有对应的已安装协议能力"),
            }
        })
    }
}
fn check_cancel(request: &Request<'_>, job: &JobGuard<'_>) -> Result<()> {
    anyhow::ensure!(
        !request.cancel.is_cancelled() && !job.cancel.is_cancelled(),
        "下载已取消"
    );
    Ok(())
}
fn publish_download(
    accounts: &Accounts,
    provider: Provider,
    scope: &str,
    part: &mut PartFile,
    final_path: &Path,
    cancel: [&CancellationToken; 2],
) -> Result<()> {
    part.file()?
        .sync_all()
        .context("无法同步 PanMarket 下载文件")?;
    drop(part.file.take());
    accounts.with_scope(provider, scope, || {
        anyhow::ensure!(
            cancel.iter().all(|token| !token.is_cancelled()),
            "下载已取消"
        );
        // The account lock covers publication; a hard link cannot overwrite an
        // existing target, including on platforms where rename would replace it.
        fs::hard_link(&part.path, final_path).context("无法原子保存 PanMarket 下载文件")?;
        if fs::remove_file(&part.path).is_err() {
            fs::remove_file(final_path).context("PanMarket 临时文件清理失败且无法回滚")?;
            bail!("PanMarket 下载临时文件清理失败");
        }
        Ok(())
    })
}
fn provider(raw: &str) -> Result<Provider> {
    match raw {
        "quark" => Ok(Provider::Quark),
        "uc" => Ok(Provider::Uc),
        _ => bail!("PanMarket 网盘提供方无效"),
    }
}
fn check_text(raw: &str) -> Result<()> {
    anyhow::ensure!(
        raw.len() <= MAX_FIELD && !raw.chars().any(char::is_control),
        "PanMarket 字段无效"
    );
    Ok(())
}
fn check_id(raw: &str) -> Result<()> {
    check_text(raw)?;
    anyhow::ensure!(!raw.is_empty() && !raw.contains('|'), "PanMarket 标识无效");
    Ok(())
}
fn encode(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}
fn decode(raw: &str) -> Result<String> {
    let mut bytes = Vec::with_capacity(raw.len());
    let raw = raw.as_bytes();
    let mut index = 0;
    while index < raw.len() {
        match raw[index] {
            b'+' => bytes.push(b' '),
            b'%' => {
                anyhow::ensure!(index + 2 < raw.len(), "PanMarket 字段编码无效");
                let hex = |byte: u8| match byte {
                    b'0'..=b'9' => Some(byte - b'0'),
                    b'a'..=b'f' => Some(byte - b'a' + 10),
                    b'A'..=b'F' => Some(byte - b'A' + 10),
                    _ => None,
                };
                let hi = hex(raw[index + 1]).context("PanMarket 字段编码无效")?;
                let lo = hex(raw[index + 2]).context("PanMarket 字段编码无效")?;
                bytes.push(hi * 16 + lo);
                index += 2;
            }
            byte => bytes.push(byte),
        }
        index += 1;
    }
    let value = String::from_utf8(bytes).context("PanMarket 字段不是 UTF-8")?;
    check_text(&value)?;
    Ok(value)
}
fn parse_directory(id: &str) -> Result<Directory> {
    let parts = id.split('|').collect::<Vec<_>>();
    anyhow::ensure!(
        parts.len() == 5 && parts[0] == "dir",
        "PanMarket 目录参数无效"
    );
    provider(parts[1])?;
    check_id(parts[2])?;
    check_id(parts[3])?;
    Ok(Directory {
        provider: parts[1].into(),
        share: parts[2].into(),
        parent: parts[3].into(),
        name: decode(parts[4])?,
    })
}
fn parse_download(id: &str) -> Result<Vec<&str>> {
    check_text(id)?;
    let parts = id.split('|').collect::<Vec<_>>();
    anyhow::ensure!(
        (6..=7).contains(&parts.len()) && parts[0] == "download",
        "PanMarket 下载参数无效"
    );
    provider(parts[1])?;
    check_id(parts[2])?;
    check_id(parts[3])?;
    check_text(parts[4])?;
    decode(parts[5])?;
    if parts.len() == 7 {
        decode(parts[6])?;
    }
    Ok(parts)
}
fn category_link(raw: &str, name: &str) -> Result<Option<Directory>> {
    check_text(raw)?;
    let Ok(address) = Url::parse(raw) else {
        return Ok(None);
    };
    if validate_url(&address).is_err() {
        return Ok(None);
    }
    let provider = match address.host_str() {
        Some("pan.quark.cn") => "quark",
        Some("drive.uc.cn") => "uc",
        _ => return Ok(None),
    };
    let parts = address
        .path_segments()
        .map(|v| v.collect::<Vec<_>>())
        .unwrap_or_default();
    if parts.len() < 2 || parts[0] != "s" || parts[1].is_empty() {
        return Ok(None);
    }
    let share = parts[1];
    let parent = parts
        .windows(2)
        .find(|p| p[0] == "folder")
        .map(|p| p[1])
        .unwrap_or("0");
    check_id(share)?;
    check_id(parent)?;
    Ok(Some(Directory {
        provider: provider.into(),
        share: share.into(),
        parent: parent.into(),
        name: name.into(),
    }))
}
fn directory_card(dir: &Directory, remark: &str) -> Value {
    let mut row = card(
        &format!(
            "dir|{}|{}|{}|{}",
            dir.provider,
            dir.share,
            dir.parent,
            encode(&dir.name)
        ),
        &dir.name,
        FOLDER_ICON,
    );
    row["vod_remarks"] = json!(remark);
    row["vod_tag"] = json!("folder");
    row["isDirectory"] = json!(true);
    row
}
fn card(id: &str, name: &str, picture: &str) -> Value {
    json!({"vod_id":id,"vod_name":name,"vod_pic":picture,"vod_remarks":""})
}
fn download_id(provider: &str, share: &str, entry: &CloudCatalogEntry) -> String {
    format!(
        "download|{provider}|{share}|{}|{}|{}|{}",
        entry.id,
        entry.token,
        encode(&entry.name),
        encode(&entry.remarks)
    )
}
fn page(list: Vec<Value>) -> Value {
    json!({"page":1,"pagecount":1,"limit":list.len(),"total":list.len(),"list":list})
}
fn name_order(collator: &CollatorBorrowed<'_>, a: &str, b: &str, sort: &str) -> std::cmp::Ordering {
    let value = collator.compare(a, b);
    if sort == "desc" {
        value.reverse()
    } else {
        value
    }
}
fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 12 && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .unwrap_or_default()
}
fn is_apk(name: &str) -> bool {
    extension(name) == "apk"
}
fn is_feimao(name: &str) -> bool {
    name.starts_with("肥猫") && extension(name) == "zip"
}
fn filename_version(name: &str) -> String {
    regex::Regex::new(r"(20\d{6})")
        .expect("fixed version expression")
        .captures(name)
        .map(|v| v[1].into())
        .unwrap_or_default()
}
fn file_type(name: &str) -> String {
    let ext = extension(name);
    match ext.as_str() {
        "apk" => "APK 应用",
        "ipa" => "IPA 文件",
        "exe" => "EXE 文件",
        "msi" => "MSI 安装包",
        "zip" => "ZIP 压缩包",
        "rar" | "7z" => "压缩包",
        "txt" => "文本文件",
        "pdf" => "PDF 文档",
        "jpg" | "jpeg" | "png" | "webp" => "图片",
        "mp4" | "mkv" | "avi" => "视频",
        "" => "文件",
        _ => return format!("{} 文件", ext.to_ascii_uppercase()),
    }
    .into()
}
fn download_directory(root: &Path) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    for component in ["downloads", "panmarket"] {
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    anyhow::ensure!(
                        metadata.file_attributes() & 0x400 == 0,
                        "PanMarket 下载目录不能为重解析点"
                    );
                }
                anyhow::ensure!(
                    metadata.is_dir() && !metadata.file_type().is_symlink(),
                    "PanMarket 下载目录不安全"
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&path).context("无法创建 PanMarket 下载目录")?
            }
            Err(_) => bail!("无法检查 PanMarket 下载目录"),
        }
    }
    Ok(path)
}
async fn download_response(
    client: &Client,
    initial: Url,
    headers: &header::HeaderMap,
    offset: u64,
    job: &JobGuard<'_>,
    request: &mut Request<'_>,
) -> Result<reqwest::Response> {
    let mut address = initial.clone();
    for _ in 0..=5 {
        check_cancel(request, job)?;
        request.remaining = request
            .remaining
            .checked_sub(1)
            .context("PanMarket 超过 HTTP 请求预算")?;
        let response = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),_=job.cancel.cancelled()=>bail!("下载已取消"),response=client.get(address.clone()).headers(headers.clone()).header(header::ACCEPT,"*/*").header(header::ACCEPT_ENCODING,"identity").header(header::RANGE,format!("bytes={offset}-")).timeout(Duration::from_secs_f64(request.timeout)).send()=>response.map_err(|error|error.without_url()).context("PanMarket 下载请求失败")?};
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .context("PanMarket 下载重定向无效")?;
            let next = address.join(location).context("PanMarket 下载重定向无效")?;
            validate_url(&next)?;
            anyhow::ensure!(
                initial.origin() == next.origin(),
                "PanMarket 拒绝跨域下载重定向"
            );
            address = next;
        } else {
            return Ok(response);
        }
    }
    bail!("PanMarket 下载重定向超过上限")
}
fn content_range(raw: &str) -> Result<(u64, u64, u64)> {
    let (range, total) = raw
        .strip_prefix("bytes ")
        .and_then(|v| v.split_once('/'))
        .context("PanMarket Content-Range 无效")?;
    let (start, end) = range
        .split_once('-')
        .context("PanMarket Content-Range 无效")?;
    let start = start.parse::<u64>()?;
    let end = end.parse::<u64>()?;
    let total = total.parse::<u64>()?;
    anyhow::ensure!(
        start <= end && end < total && total <= MAX_DOWNLOAD,
        "PanMarket Content-Range 无效"
    );
    Ok((start, end, total))
}

fn archive_path(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['\\', ':'])
        && !name.chars().any(char::is_control)
        && Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}
fn validate_archive(
    file: &mut File,
    name: &str,
    cancel: &CancellationToken,
    request_cancel: &CancellationToken,
) -> Result<Value> {
    let ext = extension(name);
    if !matches!(ext.as_str(), "apk" | "zip" | "jar" | "ipa") {
        return Ok(
            json!({"archiveValidation":if matches!(ext.as_str(),"rar"|"7z"){"unsupported"}else{"notApplicable"}}),
        );
    }
    let mut zip = zip::ZipArchive::new(file).context("PanMarket 压缩归档无效")?;
    anyhow::ensure!(
        !zip.is_empty() && zip.len() <= MAX_ITEMS,
        "PanMarket 归档文件数量无效"
    );
    let mut names = HashSet::new();
    let mut expanded = 0_u64;
    let mut manifest = None;
    let mut configurations = Vec::new();
    let mut jar_hashes = HashMap::new();
    let mut buffer = [0_u8; 64 * 1024];
    for index in 0..zip.len() {
        anyhow::ensure!(
            !cancel.is_cancelled() && !request_cancel.is_cancelled(),
            "下载已取消"
        );
        let mut entry = zip.by_index(index).context("PanMarket 归档条目无效")?;
        let path = entry.name()?.trim_end_matches('/').to_owned();
        anyhow::ensure!(
            archive_path(&path)
                && names.insert(path.to_lowercase())
                && entry
                    .unix_mode()
                    .is_none_or(|mode| mode & 0o170000 != 0o120000),
            "PanMarket 归档包含不安全或重复路径"
        );
        anyhow::ensure!(entry.size() <= MAX_DOWNLOAD, "PanMarket 归档条目过大");
        expanded = expanded
            .checked_add(entry.size())
            .context("PanMarket 归档大小溢出")?;
        anyhow::ensure!(expanded <= MAX_EXPANDED, "PanMarket 解压后体积过大");
        if entry.is_dir() {
            continue;
        }
        let collect = path == "AndroidManifest.xml"
            || (is_feimao(name) && path.rsplit('/').next() == Some("config.json"));
        anyhow::ensure!(
            !collect || entry.size() <= MAX_MANIFEST,
            "PanMarket 包元数据过大"
        );
        let mut bytes = Vec::new();
        let mut size = 0_u64;
        let mut md5 = md5::Context::new();
        loop {
            anyhow::ensure!(
                !cancel.is_cancelled() && !request_cancel.is_cancelled(),
                "下载已取消"
            );
            let read = entry
                .read(&mut buffer)
                .context("PanMarket 归档 CRC 或压缩数据校验失败")?;
            if read == 0 {
                break;
            }
            size += read as u64;
            anyhow::ensure!(size <= entry.size(), "PanMarket 归档条目长度不一致");
            if collect {
                bytes.extend_from_slice(&buffer[..read]);
            }
            if is_feimao(name) && path.ends_with(".jar") {
                md5.consume(&buffer[..read]);
            }
        }
        anyhow::ensure!(size == entry.size(), "PanMarket 归档条目不完整");
        if path == "AndroidManifest.xml" {
            manifest = Some(bytes.clone());
        }
        if is_feimao(name) {
            if path.rsplit('/').next() == Some("config.json") {
                configurations.push((path.clone(), bytes));
            }
            if path.ends_with(".jar") {
                jar_hashes.insert(path, format!("{:x}", md5.compute()));
            }
        }
    }
    let mut result =
        json!({"archiveValidation":"verified","entries":zip.len(),"expandedSize":expanded});
    if ext == "apk" {
        result["apk"] = apk_manifest(&manifest.context("APK 归档缺少 AndroidManifest.xml")?)?;
    }
    if is_feimao(name) {
        anyhow::ensure!(
            configurations.len() == 1,
            "肥猫归档缺少唯一 config.json 根目录"
        );
        let (config_path, bytes) = configurations.remove(0);
        let text = String::from_utf8(bytes)
            .context("肥猫归档 config.json 不是 UTF-8")?
            .replace(['\u{200e}', '\u{200f}', '\u{feff}'], "");
        let config: Value = serde_json::from_str(&text).context("肥猫归档 config.json 无效")?;
        let spider = config["spider"]
            .as_str()
            .context("肥猫归档缺少本地 jar 定义")?;
        let (jar, expected) = spider
            .rsplit_once(";md5;")
            .context("肥猫归档缺少 jar MD5")?;
        let jar = jar
            .trim()
            .strip_prefix("file://")
            .unwrap_or(jar.trim())
            .trim_start_matches("./");
        anyhow::ensure!(
            archive_path(jar)
                && jar.to_ascii_lowercase().ends_with(".jar")
                && expected.len() == 32
                && expected.bytes().all(|b| b.is_ascii_hexdigit()),
            "肥猫归档本地 jar 或 MD5 无效"
        );
        let root = config_path.strip_suffix("config.json").unwrap_or("");
        let actual = jar_hashes
            .get(&format!("{root}{jar}"))
            .context("肥猫归档缺少所声明 jar")?;
        anyhow::ensure!(
            actual.eq_ignore_ascii_case(expected),
            "肥猫归档 jar MD5 不一致"
        );
        let version = s(&config, "version");
        check_text(&version)?;
        result["version"] = json!(if version.trim().is_empty() {
            filename_version(name)
        } else {
            version.trim().into()
        });
        result["package"] = json!("feimao");
        result["jarMd5Verified"] = json!(true);
        result["activated"] = json!(false);
    }
    Ok(result)
}

fn apk_manifest(bytes: &[u8]) -> Result<Value> {
    if bytes.starts_with(b"<") || bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        let text = std::str::from_utf8(bytes)
            .context("APK 清单编码无效")?
            .trim_start_matches('\u{feff}');
        let xml = roxmltree::Document::parse(text).context("APK 清单 XML 无效")?;
        let root = xml.root_element();
        anyhow::ensure!(
            root.tag_name().name() == "manifest",
            "APK 缺少 manifest 元素"
        );
        let attr = |name| {
            root.attributes()
                .find(|a| a.name() == name)
                .map(|a| a.value())
        };
        return manifest_metadata(
            attr("package"),
            attr("versionName"),
            attr("versionCode").and_then(|v| v.parse::<u64>().ok()),
        );
    }
    binary_manifest(bytes)
}
fn manifest_metadata(
    package: Option<&str>,
    name: Option<&str>,
    code: Option<u64>,
) -> Result<Value> {
    let package = package
        .filter(|v| !v.is_empty())
        .context("APK 清单缺少包名")?;
    check_text(package)?;
    if let Some(name) = name {
        check_text(name)?;
    }
    Ok(
        json!({"package":package,"versionName":name,"versionCode":code,"installedVersion":Value::Null}),
    )
}
fn u16_at(bytes: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(
        bytes
            .get(offset..offset + 2)
            .context("APK 二进制 XML 越界")?
            .try_into()?,
    ))
}
fn u32_at(bytes: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        bytes
            .get(offset..offset + 4)
            .context("APK 二进制 XML 越界")?
            .try_into()?,
    ))
}
fn pool_length(bytes: &[u8], offset: &mut usize, utf8: bool) -> Result<usize> {
    if utf8 {
        let a = *bytes.get(*offset).context("APK 字符串池越界")? as usize;
        *offset += 1;
        if a & 0x80 == 0 {
            return Ok(a);
        }
        let b = *bytes.get(*offset).context("APK 字符串池越界")? as usize;
        *offset += 1;
        Ok(((a & 0x7f) << 8) | b)
    } else {
        let a = u16_at(bytes, *offset)? as usize;
        *offset += 2;
        if a & 0x8000 == 0 {
            return Ok(a);
        }
        let b = u16_at(bytes, *offset)? as usize;
        *offset += 2;
        Ok(((a & 0x7fff) << 16) | b)
    }
}
fn string_pool(bytes: &[u8]) -> Result<Vec<String>> {
    let header = u16_at(bytes, 2)? as usize;
    let count = u32_at(bytes, 8)? as usize;
    let flags = u32_at(bytes, 16)?;
    let start = u32_at(bytes, 20)? as usize;
    anyhow::ensure!(
        header >= 28
            && count <= MAX_ITEMS
            && start >= header.saturating_add(count * 4)
            && start <= bytes.len(),
        "APK 字符串池结构无效"
    );
    let utf8 = flags & 0x100 != 0;
    let mut strings = Vec::with_capacity(count);
    for i in 0..count {
        let mut offset = start
            .checked_add(u32_at(bytes, header + i * 4)? as usize)
            .context("APK 字符串池偏移溢出")?;
        let length = pool_length(bytes, &mut offset, utf8)?;
        let value = if utf8 {
            let size = pool_length(bytes, &mut offset, true)?;
            anyhow::ensure!(
                size <= MAX_FIELD && bytes.get(offset + size) == Some(&0),
                "APK UTF-8 字符串长度无效"
            );
            let value =
                std::str::from_utf8(bytes.get(offset..offset + size).context("APK 字符串越界")?)?
                    .to_owned();
            anyhow::ensure!(
                value.encode_utf16().count() == length,
                "APK UTF-8 字符串字符数不一致"
            );
            value
        } else {
            anyhow::ensure!(
                length <= MAX_FIELD && u16_at(bytes, offset + length * 2)? == 0,
                "APK UTF-16 字符串长度无效"
            );
            let units = (0..length)
                .map(|i| u16_at(bytes, offset + i * 2))
                .collect::<Result<Vec<_>>>()?;
            String::from_utf16(&units).context("APK UTF-16 字符串无效")?
        };
        strings.push(value);
    }
    Ok(strings)
}
fn binary_manifest(bytes: &[u8]) -> Result<Value> {
    anyhow::ensure!(
        u16_at(bytes, 0)? == 3
            && u16_at(bytes, 2)? == 8
            && u32_at(bytes, 4)? as usize == bytes.len(),
        "APK 二进制 XML 头无效"
    );
    let mut offset = 8;
    let mut strings = Vec::new();
    while offset < bytes.len() {
        let kind = u16_at(bytes, offset)?;
        let header = u16_at(bytes, offset + 2)? as usize;
        let size = u32_at(bytes, offset + 4)? as usize;
        anyhow::ensure!(
            header >= 8 && size >= header && size <= bytes.len() - offset,
            "APK 二进制 XML 块无效"
        );
        let chunk = &bytes[offset..offset + size];
        if kind == 1 {
            strings = string_pool(chunk)?;
        }
        if kind == 0x102 {
            anyhow::ensure!(header >= 16 && size >= 36, "APK 元素头无效");
            let name = u32_at(chunk, 20)? as usize;
            let element = strings.get(name).context("APK 元素名越界")?;
            if element == "manifest" {
                let start = 16 + u16_at(chunk, 24)? as usize;
                let width = u16_at(chunk, 26)? as usize;
                let count = u16_at(chunk, 28)? as usize;
                anyhow::ensure!(
                    width >= 20
                        && count <= 1024
                        && start >= 36
                        && start
                            .checked_add(width * count)
                            .is_some_and(|end| end <= size),
                    "APK 属性结构无效"
                );
                let mut package = None;
                let mut version_name = None;
                let mut version_code = None;
                for index in 0..count {
                    let pos = start + index * width;
                    let key = strings
                        .get(u32_at(chunk, pos + 4)? as usize)
                        .context("APK 属性名越界")?;
                    let raw = u32_at(chunk, pos + 8)?;
                    let data_type = chunk[pos + 15];
                    let data = u32_at(chunk, pos + 16)?;
                    let value = if raw != u32::MAX {
                        Some(
                            strings
                                .get(raw as usize)
                                .context("APK 属性字符串越界")?
                                .as_str(),
                        )
                    } else if data_type == 3 {
                        Some(
                            strings
                                .get(data as usize)
                                .context("APK 属性值越界")?
                                .as_str(),
                        )
                    } else {
                        None
                    };
                    match key.as_str() {
                        "package" => package = value,
                        "versionName" => version_name = value,
                        "versionCode" => {
                            version_code = if matches!(data_type, 0x10 | 0x11) {
                                Some(data as u64)
                            } else {
                                value.and_then(|v| v.parse::<u64>().ok())
                            }
                        }
                        _ => {}
                    }
                }
                return manifest_metadata(package, version_name, version_code);
            }
        }
        offset += size;
    }
    bail!("APK 二进制 XML 缺少 manifest 元素")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_initialization_never_accumulates_partial_categories_across_retries() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        let site = json!({
            "spiderClass":"com.github.catvod.spider.PanMarket",
            "ext":{"categories":[
                {"name":"有效目录","url":"https://pan.quark.cn/s/share"},
                {"name":"invalid\ncategory","url":"https://drive.uc.cn/s/share"}
            ]}
        });
        let cloud = Arc::new(QuarkUc::new(&site, store.clone()).unwrap());
        let market = PanMarket::new(&site, store.clone(), cloud).unwrap();
        let cancel = CancellationToken::new();
        let mut request = Request::new(&site, 1.0, &cancel).unwrap();
        let mut counts = Vec::new();
        for _ in 0..3 {
            assert!(market.initialize(&mut request).await.is_err());
            let state = market.state.lock().await;
            assert!(!state.initialized);
            counts.push(state.categories.len());
        }
        assert_eq!(counts, [0, 0, 0]);
        assert!(!store.root.join("downloads").exists());
    }

    fn staged(path: PathBuf) -> PartFile {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.write_all(b"new download").unwrap();
        PartFile {
            path,
            file: Some(file),
        }
    }

    #[test]
    fn final_publication_rejects_cleared_switched_and_cancelled_scopes_without_stale_files() {
        for mode in ["clear", "switch", "request-cancel", "job-cancel"] {
            let folder = tempfile::tempdir().unwrap();
            let store = Arc::new(Store::open(folder.path()).unwrap());
            let accounts = Accounts::new(store.clone());
            accounts
                .set_primary(Provider::Quark, "__pus=fixture")
                .unwrap();
            let scope = accounts.scope(Provider::Quark).unwrap();
            let request_cancel = CancellationToken::new();
            let job_cancel = CancellationToken::new();
            match mode {
                "clear" => accounts.clear(Provider::Quark).unwrap(),
                "switch" => accounts
                    .set_primary(Provider::Quark, "__pus=replacement")
                    .unwrap(),
                "request-cancel" => request_cancel.cancel(),
                "job-cancel" => job_cancel.cancel(),
                _ => unreachable!(),
            }
            let before = store.read("cloud-accounts", json!({})).unwrap();
            let part_path = folder.path().join("download.part");
            let final_path = folder.path().join("download.apk");
            let mut part = staged(part_path.clone());
            assert!(
                publish_download(
                    &accounts,
                    Provider::Quark,
                    &scope,
                    &mut part,
                    &final_path,
                    [&request_cancel, &job_cancel],
                )
                .is_err(),
                "{mode}"
            );
            drop(part);
            assert!(!part_path.exists(), "{mode}");
            assert!(!final_path.exists(), "{mode}");
            assert_eq!(
                store.read("cloud-accounts", json!({})).unwrap(),
                before,
                "{mode}"
            );
        }
    }

    #[test]
    fn final_publication_preserves_existing_targets_and_account_data() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        let accounts = Accounts::new(store.clone());
        accounts
            .set_primary(Provider::Quark, "__pus=fixture")
            .unwrap();
        let scope = accounts.scope(Provider::Quark).unwrap();
        let before = store.read("cloud-accounts", json!({})).unwrap();
        let part_path = folder.path().join("download.part");
        let final_path = folder.path().join("download.apk");
        fs::write(&final_path, b"existing download").unwrap();
        let mut part = staged(part_path.clone());
        let cancel = CancellationToken::new();
        assert!(
            publish_download(
                &accounts,
                Provider::Quark,
                &scope,
                &mut part,
                &final_path,
                [&cancel, &cancel],
            )
            .is_err()
        );
        drop(part);
        assert_eq!(fs::read(&final_path).unwrap(), b"existing download");
        assert!(!part_path.exists());
        assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
    }
}
