// Static translation of Config in the installed archive (SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f).
// Credential entry and clipboard writes are trusted Rust UI actions; adapter
// responses contain only intent and local status, never account credentials.
use super::*;
use crate::{
    accounts::{Accounts, Provider},
    storage::Store,
};

const MENU: [(&str, &str); 11] = [
    ("delQuark", "清除夸克Cookie"),
    ("addQuark", "设置夸克Cookie"),
    ("delBaidu", "删除百度Cookie"),
    ("addBaidu", "设置百度Cookie"),
    ("delGuangya", "删除光鸭Cookie"),
    ("addGuangya", "设置光鸭Cookie"),
    ("delUc", "清除UC盘Cookie"),
    ("addUc", "设置UC盘Cookie"),
    ("addPanInput", "推送网盘授权"),
    ("delBili", "删除B站Cookie"),
    ("addBili", "设置B站Cookie"),
];

pub(super) struct Config {
    accounts: Accounts,
}
impl Config {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            accounts: Accounts::new(store),
        }
    }
    fn menu() -> Vec<Value> {
        MENU.into_iter()
            .map(|(id, name)| card(id, name, ""))
            .collect()
    }
    fn home(&self) -> Value {
        json!({
            "class":[{"type_id":"config","type_name":"肥猫宝贝"},{"type_id":"go","type_name":"状态显示"}],
            "list":Self::menu(),"filters":{}
        })
    }
    fn category(&self, params: &Value) -> Result<Value> {
        match params["tid"]
            .as_str()
            .context("Config 分类需要字符串 tid")?
        {
            "config" => Ok(page(Self::menu())),
            "go" => {
                let accounts = self
                    .accounts
                    .statuses()?
                    .into_iter()
                    .map(|status| {
                        json!({
                            "provider":status.provider.key(), "label":status.provider.label(),
                            "configured":status.configured, "updatedAt":status.updated_at
                        })
                    })
                    .collect::<Vec<_>>();
                let configured = accounts
                    .iter()
                    .filter(|status| status["configured"] == true)
                    .count();
                let mut result = page(vec![
                    card("noneed", "Rust 原生服务", "已就绪；无需 Go 或 so 侧车"),
                    card(
                        "copyquark",
                        "复制夸克Cookie",
                        "仅在受信任的本机界面写入剪贴板",
                    ),
                ]);
                result["runtime"] = json!("rust-native");
                result["externalProcess"] = json!(false);
                result["configuredAccounts"] = json!(configured);
                result["accounts"] = json!(accounts);
                Ok(result)
            }
            _ => bail!("Config 分类无效"),
        }
    }
    fn action(&self, name: &str) -> Result<Value> {
        let name = checked_action(name)?;
        let authorize = match name {
            "addAli" => Some(Provider::Ali),
            "addQuark" => Some(Provider::Quark),
            "addUc" | "addUcTv" => Some(Provider::Uc),
            "addBaidu" => Some(Provider::Baidu),
            "addGuangya" => Some(Provider::Guangya),
            "addBili" => Some(Provider::Bili),
            _ => None,
        };
        if let Some(provider) = authorize {
            let mut intent = json!({"kind":"authorizeAccount","provider":provider.key()});
            if name == "addUcTv" {
                intent["mode"] = json!("tv");
            }
            return Ok(json!({"ok":true,"uiAction":intent}));
        }
        let clear = match name {
            "delAli" => Some(Provider::Ali),
            "delQuark" => Some(Provider::Quark),
            "delUc" => Some(Provider::Uc),
            "delBaidu" => Some(Provider::Baidu),
            "delGuangya" => Some(Provider::Guangya),
            "delBili" => Some(Provider::Bili),
            _ => None,
        };
        if let Some(provider) = clear {
            self.accounts.clear(provider)?;
            return Ok(json!({"ok":true,"cleared":provider.key(),"message":"执行完毕"}));
        }
        match name {
            "addPanInput" => Ok(json!({"ok":true,"uiAction":{"kind":"authorizeAccount"}})),
            "copyquark" => Ok(
                json!({"ok":true,"uiAction":{"kind":"copyAccountCredential","provider":"quark"}}),
            ),
            "startgo" | "startso" | "noneed" => Ok(json!({
                "ok":true,"runtime":"rust-native","ready":true,"externalProcess":false,
                "message":"Rust 原生服务已就绪，无需启动 Go 或 so 侧车"
            })),
            _ => bail!("Config 动作无效"),
        }
    }
}
fn checked_action(name: &str) -> Result<&str> {
    if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
        bail!("Config 动作为空、过长或含控制字符");
    }
    Ok(name)
}
fn action_param(params: &Value) -> Result<&str> {
    let fields = params.as_object().context("Config 动作参数必须为对象")?;
    if fields
        .keys()
        .any(|key| !matches!(key.as_str(), "action" | "id"))
    {
        bail!("Config 动作包含未允许的字段");
    }
    let action = params.get("action");
    let id = params.get("id");
    if action.is_some() && id.is_some() && action != id {
        bail!("Config 动作字段冲突");
    }
    checked_action(
        action
            .or(id)
            .and_then(Value::as_str)
            .context("Config 动作需要字符串 action 或 id")?,
    )
}
fn detail_param(params: &Value) -> Result<&str> {
    let ids = params["ids"]
        .as_array()
        .filter(|ids| ids.len() == 1)
        .context("Config 详情需要一个动作 ID")?;
    checked_action(ids[0].as_str().context("Config 动作 ID 必须为字符串")?)
}
fn card(id: &str, name: &str, remarks: &str) -> Value {
    json!({"vod_id":id,"vod_name":name,"vod_pic":"","vod_remarks":remarks,"vod_tag":"action"})
}
fn page(items: Vec<Value>) -> Value {
    json!({"page":1,"pagecount":1,"limit":items.len(),"total":items.len(),"list":items})
}
impl SourceAdapter for Config {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if request.cancel.is_cancelled() {
                bail!("请求已取消");
            }
            match method {
                "home" => Ok(self.home()),
                "category" => self.category(params),
                "detail" => self.action(detail_param(params)?),
                "action" => self.action(action_param(params)?),
                "search" => Ok(page(Vec::new())),
                "player" => bail!("请配置参数"),
                _ => bail!("Config 没有对应的已安装协议能力"),
            }
        })
    }
}
