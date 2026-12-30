use super::{credential, policy, vision};
use crate::{change_store, AppState};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{redirect, Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{net::IpAddr, sync::Mutex, time::Duration};
use tauri::{AppHandle, Manager};
use zeroize::Zeroizing;

static CONFIG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    #[default]
    Untested,
    Text,
    Tools,
    Json,
    Prompt,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub enabled: bool,
    pub base_url: String,
    pub model: String,
    pub format: Format,
    pub vision: bool,
    pub vision_tools: bool,
    pub revision: String,
    /// 空字符串表示不发送参数，由服务商决定；否则为 none / low / medium / high。
    #[serde(default)]
    pub reasoning_effort: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicConfig {
    config: Config,
    has_key: bool,
    local: bool,
}

fn local(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn normalize(base: &str) -> Result<String, String> {
    let base = base.trim();
    let url = Url::parse(base).map_err(|_| "请填写完整的 API 基础地址，包含协议和版本路径")?;
    if base.len() > 600
        || base.contains(['\\', '@'])
        || base.chars().any(char::is_control)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || (url.scheme() == "http" && local(&url)))
    {
        return Err(
            "远程 API 仅支持 HTTPS，本机可用 HTTP。请去除账号、密钥、查询参数和片段".into(),
        );
    }
    let s = url.as_str().trim_end_matches('/');
    let base = s
        .strip_suffix("/chat/completions")
        .unwrap_or(s)
        .trim_end_matches('/');
    if base.ends_with("/responses") {
        return Err("当前仅支持 Chat Completions，请填写对应的 API 基础地址".into());
    }
    Ok(base.to_string())
}

fn get(app: &AppHandle) -> Config {
    app.state::<AppState>().store.lock().unwrap().ai.clone()
}

fn secret(config: &Config) -> Result<Option<Zeroizing<String>>, String> {
    let Some(data) = credential::read()? else {
        return Ok(None);
    };
    Ok(data
        .split_once('\n')
        .filter(|(url, _)| *url == config.base_url)
        .map(|(_, key)| Zeroizing::new(key.to_owned())))
}

fn public(config: Config) -> Result<PublicConfig, String> {
    let local = Url::parse(&config.base_url).is_ok_and(|u| local(&u));
    let has_key = !config.base_url.is_empty() && secret(&config)?.is_some();
    Ok(PublicConfig {
        config,
        has_key,
        local,
    })
}

#[tauri::command(async)]
pub fn ai_get_config(app: AppHandle) -> Result<PublicConfig, String> {
    let _guard = CONFIG_LOCK.lock().unwrap();
    public(get(&app))
}

#[tauri::command(async)]
pub fn ai_save_config(
    app: AppHandle,
    base_url: String,
    model: String,
    enabled: bool,
    key: Option<String>,
    reasoning_effort: Option<String>,
) -> Result<PublicConfig, String> {
    let key = key.map(Zeroizing::new);
    let base_url = normalize(&base_url)?;
    let model = model.trim().to_string();
    if model.is_empty() || model.len() > 160 || model.chars().any(char::is_control) {
        return Err("请填写服务商提供的模型 ID".into());
    }
    let reasoning_effort = reasoning_effort.unwrap_or_default().trim().to_ascii_lowercase();
    if !matches!(reasoning_effort.as_str(), "" | "none" | "low" | "medium" | "high") {
        return Err("思考模式参数无效".into());
    }
    let _guard = CONFIG_LOCK.lock().unwrap();
    let old = get(&app);
    let before = credential::read()?;
    let after = if let Some(key) = key.as_ref() {
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("API Key 不能包含空格、换行或非英文字符".into());
        }
        Some(Zeroizing::new(format!("{base_url}\n{}", key.as_str())))
    } else if before
        .as_ref()
        .is_some_and(|s| s.split_once('\n').is_some_and(|(url, _)| url == base_url))
    {
        before.clone()
    } else {
        None
    };
    if enabled && !Url::parse(&base_url).is_ok_and(|u| local(&u)) && after.is_none() {
        return Err("远端模型需要 API Key。切换地址后请重新输入密钥".into());
    }
    let mut next = Config {
        base_url,
        model,
        enabled,
        reasoning_effort,
        revision: super::id(),
        ..Default::default()
    };
    if next.base_url == old.base_url && next.model == old.model && before == after {
        next.format = old.format;
        next.vision = old.vision;
        next.vision_tools = old.vision_tools;
    }
    super::interrupt(&app, None, "模型配置已变化，请重新开始");
    if before != after {
        credential::store(after.as_ref().map(|v| v.as_str()))?;
    }
    if let Err(e) = change_store(&app, |store| {
        store.ai = next.clone();
        Ok(())
    }) {
        if before != after {
            credential::store(before.as_ref().map(|v| v.as_str()))?;
        }
        return Err(e);
    }
    public(next)
}

#[tauri::command(async)]
pub fn ai_forget_key(app: AppHandle) -> Result<PublicConfig, String> {
    let _guard = CONFIG_LOCK.lock().unwrap();
    super::interrupt(&app, None, "AI 密钥已清除");
    credential::store(None)?;
    change_store(&app, |store| {
        store.ai.enabled = false;
        store.ai.format = Format::Untested;
        store.ai.vision = false;
        store.ai.vision_tools = false;
        store.ai.revision = super::id();
        Ok(())
    })?;
    public(get(&app))
}

pub(super) struct Provider {
    client: Client,
    pub config: Config,
    key: Option<Zeroizing<String>>,
}

pub(super) struct Reply {
    pub content: String,
    pub tokens: Option<u64>,
}

const UNSUPPORTED: &str = "模型拒绝了输入格式，请核对模型 ID、协议和图片支持";

impl Provider {
    pub fn load(app: &AppHandle, revision: &str) -> Result<Self, String> {
        let _guard = CONFIG_LOCK.lock().unwrap();
        let config = get(app);
        if !config.enabled || config.revision.is_empty() || config.revision != revision {
            return Err("AI 模型未启用或配置已变更，请重新打开助手".into());
        }
        if normalize(&config.base_url)? != config.base_url {
            return Err("请重新保存 AI 模型地址".into());
        }
        let key = secret(&config)?;
        let local = Url::parse(&config.base_url).is_ok_and(|u| local(&u));
        if !local && key.is_none() {
            return Err("请重新保存此地址对应的 API Key".into());
        }
        // 与 Tauri 更新器使用同一个 rustls 提供程序。
        #[allow(deprecated)]
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        // 思考模式响应更慢，按档位放宽单次请求超时；关闭或默认仍为 20 秒。
        let seconds = match config.reasoning_effort.as_str() {
            "low" => 60,
            "medium" => 90,
            "high" => 120,
            _ => 20,
        };
        let mut builder = Client::builder()
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(seconds))
            .retry(reqwest::retry::never());
        if local {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|_| "无法初始化模型连接")?;
        Ok(Self {
            config,
            client,
            key,
        })
    }

    // 在任务的后台线程内驱动异步请求。暂停时直接丢弃 future，不等待模型超时。
    pub fn request(
        &self,
        system: &str,
        input: &str,
        image: Option<&[u8]>,
        format: Format,
        visual_tools: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Reply, String> {
        let content = match image {
            Some(png) => json!([
                {"type":"text", "text":input},
                {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}",STANDARD.encode(png))}}
            ]),
            None => json!(input),
        };
        let system = if format == Format::Tools {
            format!("{system}\n当前处于函数调用模式。上述 JSON 中 action 对应函数名，其余字段为参数。不输出文字，只调用一个函数。")
        } else {
            system.to_owned()
        };
        let mut payload = json!({
            "model":self.config.model, "stream":false,
            "messages":[{"role":"system","content":system},{"role":"user","content":content}]
        });
        if !self.config.reasoning_effort.is_empty() {
            payload["reasoning_effort"] = json!(self.config.reasoning_effort);
        }
        if format == Format::Json {
            payload["response_format"] = json!({"type":"json_object"});
        } else if format == Format::Tools {
            payload["tools"] = if visual_tools {
                super::visual::tools()
            } else {
                policy::tools()
            };
            payload["tool_choice"] = json!("required");
            payload["parallel_tool_calls"] = json!(false);
        }
        let mut request = self
            .client
            .post(format!("{}/chat/completions", self.config.base_url))
            .json(&payload);
        if let Some(key) = &self.key {
            request = request.bearer_auth(key.as_str());
        }
        tauri::async_runtime::block_on(async {
            let mut future = std::pin::pin!(send(request, format));
            loop {
                if cancelled() {
                    return Err("模型请求已取消".into());
                }
                if let Ok(out) = tokio::time::timeout(Duration::from_millis(80), &mut future).await
                {
                    return out;
                }
            }
        })
    }
}

async fn send(request: reqwest::RequestBuilder, format: Format) -> Result<Reply, String> {
    let mut response = request.send().await.map_err(|e| {
        if e.is_timeout() {
            "模型响应超时，请检查网络或换用更快的模型"
        } else {
            "无法连接模型，请检查地址、网络和证书"
        }
    })?;
    if !response.status().is_success() {
        return Err(match response.status().as_u16() {
            401 | 403 => "鉴权失败，请检查 API Key 和模型权限",
            404 => "未找到 Chat Completions 接口或模型，请核对地址与模型 ID",
            400 | 415 | 422 => UNSUPPORTED,
            429 => "模型服务限流或额度不足，请稍后再试",
            300..=399 => "出于密钥安全考虑，已阻止模型请求重定向",
            _ => "模型服务暂时不可用",
        }
        .into());
    }
    let mut buf = vec![];
    while let Some(chunk) = response.chunk().await.map_err(|_| "读取模型结果失败")? {
        if buf.len() + chunk.len() > 512 * 1024 {
            return Err("模型响应过大".into());
        }
        buf.extend_from_slice(&chunk);
    }
    parse_reply(&buf, format)
}

fn parse_reply(buf: &[u8], format: Format) -> Result<Reply, String> {
    let data: Value = serde_json::from_slice(buf).map_err(|_| "模型未返回兼容的 JSON 响应")?;
    let choices = data["choices"]
        .as_array()
        .filter(|v| v.len() == 1)
        .ok_or("模型应返回一条完整结果")?;
    let choice = &choices[0];
    let msg = &choice["message"];
    let finish = choice["finish_reason"].as_str();
    if !msg["refusal"].is_null() || !msg["function_call"].is_null() {
        return Err("模型拒绝或返回了旧式调用，未执行动作".into());
    }
    let tokens = data["usage"]["total_tokens"].as_u64();
    if format == Format::Tools {
        let calls = msg["tool_calls"].as_array().ok_or(UNSUPPORTED)?;
        // 部分兼容接口会在 tool_calls 同时附带说明文字，只要恰好一个函数调用即可。
        if calls.len() != 1
            || calls[0]["type"] != "function"
            || !matches!(finish, Some("tool_calls" | "stop"))
        {
            return Err(UNSUPPORTED.into());
        }
        let call = &calls[0]["function"];
        let name = call["name"].as_str().ok_or(UNSUPPORTED)?;
        let args = call["arguments"]
            .as_str()
            .filter(|s| s.len() <= 16_384)
            .ok_or(UNSUPPORTED)?;
        let mut obj = serde_json::from_str::<serde_json::Map<String, Value>>(args)
            .map_err(|_| UNSUPPORTED)?;
        if obj.insert("action".into(), json!(name)).is_some() {
            return Err(UNSUPPORTED.into());
        }
        return Ok(Reply {
            content: Value::Object(obj).to_string(),
            tokens,
        });
    }
    if finish != Some("stop") || (!msg["tool_calls"].is_null() && msg["tool_calls"] != json!([])) {
        return Err("模型结果不完整或包含额外工具调用，未执行动作".into());
    }
    let content = msg["content"]
        .as_str()
        .map(strip_thinking)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s.len() <= 16_384)
        .ok_or("模型结果为空或过长")?;
    Ok(Reply { content, tokens })
}

// 部分思考模型把推理过程内联在 content 的 <think>…</think> 中，只保留最终回答。
fn strip_thinking(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find("</think>") else {
            return out;
        };
        rest = &rest[start + end + "</think>".len()..];
    }
    out.push_str(rest);
    out
}

#[tauri::command]
pub async fn ai_probe(app: AppHandle, revision: String) -> Result<PublicConfig, String> {
    crate::device_query(move || {
        let ai = Provider::load(&app, &revision)?;
        let changed = || get(&app).revision != revision;
        let mut format=Format::Text;
        for mode in [Format::Tools,Format::Json,Format::Prompt] {
            match ai.request(policy::PROMPT,"只查当前电量",None,mode,false,&changed) {
                Ok(r) if policy::is_battery(&r.content)=>{format=mode;break;}
                Err(e) if e!=UNSUPPORTED || mode==Format::Prompt=>return Err(e),
                _=>{}
            }
        }
        let (sample, answer) = vision::sample()?;
        // 只用合成图探测图文联合调用。真实截图不因格式不兼容而重发。
        // 回复允许附带解释或代码围栏，只核对提取出的 JSON 字段。
        let vision_tools = format == Format::Tools && ai.request(
            "调用 finish，result 填写从左到右的四个小写英文色名，用逗号连接，不加空格。色名只可为 red、green、blue、yellow。",
            "图片中四种颜色依次是什么？", Some(&sample), Format::Tools, true, &changed)
            .is_ok_and(|r| policy::extract_json_object(&r.content).is_some_and(|v| {
                v.get("action").and_then(Value::as_str) == Some("finish")
                    && v.get("result").and_then(Value::as_str) == Some(answer.as_str())
            }));
        let vision = vision_tools || ai.request("按从左到右的顺序判断四个色块。只输出 JSON，color 字段为四个小写英文色名，用逗号连接，不加空格。色名只可为 red、green、blue、yellow。",
            "图片中四种颜色依次是什么？", Some(&sample), format.for_observation(), false, &changed)
            .is_ok_and(|r| policy::extract_json_object(&r.content).is_some_and(|v| {
                v.get("color")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.trim().eq_ignore_ascii_case(&answer))
            }));
        let _guard = CONFIG_LOCK.lock().unwrap();
        if changed() { return Err("配置已变化，请重新测试".into()); }
        super::interrupt(&app, None, "模型能力已刷新，请重新开始");
        change_store(&app, |store| {
            store.ai.format = format;
            store.ai.vision = vision;
            store.ai.vision_tools = vision_tools;
            store.ai.revision = super::id();
            Ok(())
        })?;
        public(get(&app))
    }).await
}

impl Format {
    pub fn for_observation(self) -> Self {
        if self == Self::Tools {
            Self::Prompt
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_inline_thinking_blocks() {
        assert_eq!(
            strip_thinking("<think>先想一想 {不是json}</think>\n{\"action\":\"battery\"}"),
            "\n{\"action\":\"battery\"}"
        );
        assert_eq!(strip_thinking("plain"), "plain");
        assert_eq!(strip_thinking("<think>unterminated"), "");
    }

    #[test]
    fn config_keeps_reasoning_effort_field() {
        let config: Config = serde_json::from_str("{\"enabled\":true}").unwrap();
        assert_eq!(config.reasoning_effort, "");
        let config: Config =
            serde_json::from_str("{\"reasoningEffort\":\"high\"}").unwrap();
        assert_eq!(config.reasoning_effort, "high");
    }
}
