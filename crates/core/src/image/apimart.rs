//! 云端生图：APIMart（https://docs.apimart.ai/cn）。
//!
//! 提交是异步的：`POST /images/generations` 拿到任务号，再轮询 `GET /tasks/{id}` 直到完成。
//! 结果只给一个 24 小时后失效的链接，所以下载下来存进数据目录的 images/，和本地画的图一样管理。
//! 参考图直接以 base64 data URI 发过去，不用先上传。

use super::{Image, ImageConfig, ImageRequest, SIZES};
use crate::{Error, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};

/// 等一张图最多等多久。官方建议至少 3 分钟，4K 会更慢
const WAIT: Duration = Duration::from_secs(480);

/// 请求体。三个模型的写法不一样：GPT Image 的清晰度是小写；Seedream 5.5 最高只收 2K，4K 要在 size 里写像素
pub(crate) fn body(model: &str, req: &ImageRequest, default_resolution: &str, refs: Vec<String>) -> Value {
    let size = req.size.as_deref().unwrap_or(SIZES[0].0);
    let ratio = SIZES.iter().find(|(s, ..)| *s == size).map_or("1:1", |(_, r, _)| r);
    let res = req.resolution.as_deref().unwrap_or(default_resolution).to_uppercase();
    let mut body = json!({"model": model, "prompt": req.prompt, "n": 1, "size": ratio, "resolution": res});
    if model.starts_with("gpt-image") {
        body["resolution"] = res.to_lowercase().into();
    }
    if model.starts_with("seedream") && res == "4K" {
        // 不超过 3840x2160 的像素总数，宽高是 16 的倍数
        let pixels = match ratio {
            "2:3" => "2336x3504",
            "9:16" => "2160x3840",
            "3:2" => "3504x2336",
            "16:9" => "3840x2160",
            _ => "2880x2880",
        };
        body["size"] = pixels.into();
        body.as_object_mut().unwrap().remove("resolution");
    }
    if !refs.is_empty() {
        body["image_urls"] = refs.into();
    }
    body
}

/// 参考图单张上限（10 MB）与下载结果图上限（50 MB）
const MAX_REF_BYTES: u64 = 10 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: usize = 50 * 1024 * 1024;

/// 本机图片读成 data URI。不存在、超过上限或不是合法图片格式时跳过
fn data_uri(path: &str) -> Option<String> {
    use base64::Engine;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_REF_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let mime = match ext(&bytes)? {
        "jpg" => "image/jpeg",
        "webp" => "image/webp",
        _ => "image/png",
    };
    Some(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

/// 任务查询的结果：还在做是 None；做完了是图片链接；失败了是原因
pub(crate) fn outcome(v: &Value) -> Option<std::result::Result<String, String>> {
    let data = &v["data"];
    match data["status"].as_str().unwrap_or_default() {
        "completed" => Some(data["result"]["images"][0]["url"][0].as_str().map(String::from).ok_or_else(|| "任务完成了，但没有返回图片".to_string())),
        "failed" | "cancelled" => {
            Some(Err(data["error"]["message"].as_str().or(v["error"]["message"].as_str()).unwrap_or("任务失败，没有说明原因").to_string()))
        }
        _ => None,
    }
}

/// 接口报错时给人看的一句话
fn http_error(status: reqwest::StatusCode, v: &Value) -> Error {
    let msg = v["error"]["message"].as_str().or(v["message"].as_str()).unwrap_or("未知错误");
    Error::Msg(match status.as_u16() {
        401 => "APIMart 的 API Key 不对（设置 → 生图服务）".into(),
        402 => "APIMart 账户余额不足".into(),
        _ => format!("APIMart 生图失败（{status}）：{msg}"),
    })
}

/// 下载回来的图片的扩展名，严格按文件头认（PNG / JPEG / RIFF+WEBP）
fn ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

pub(crate) async fn submit(cfg: &ImageConfig, req: &ImageRequest) -> Result<String> {
    if cfg.api_key.trim().is_empty() {
        return Err(Error::Msg("还没有填 APIMart 的 API Key（设置 → 生图服务）".into()));
    }
    let base = cfg.api_url.trim_end_matches('/');
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
    let refs = req.refs.iter().take(4).filter_map(|p| data_uri(p)).collect();

    let resp = client
        .post(format!("{base}/images/generations"))
        .bearer_auth(cfg.api_key.trim())
        .timeout(Duration::from_secs(120))
        .json(&body(&cfg.model, req, &cfg.resolution, refs))
        .send()
        .await?;
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(http_error(status, &v));
    }
    let task = v["data"][0]["task_id"].as_str().ok_or_else(|| Error::Msg(format!("APIMart 没有返回任务号：{v}")))?.to_string();
    validate_task(&task)?;
    Ok(task)
}

fn validate_task(task: &str) -> Result<()> {
    if task.is_empty() || task.len() > 256 || !task.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(Error::Msg(format!("APIMart 返回了异常的任务号：{task}")));
    }

    Ok(())
}

pub(crate) async fn collect(images_dir: &Path, cfg: &ImageConfig, task: &str) -> Result<Image> {
    validate_task(task)?;
    if cfg.api_key.trim().is_empty() {
        return Err(Error::Msg("缺少生图服务密钥".into()));
    }
    let base = cfg.api_url.trim_end_matches('/');
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
    let deadline = Instant::now() + WAIT;
    let mut consecutive_errs = 0u32;
    let url = loop {
        tokio::time::sleep(Duration::from_secs(4)).await;
        match client.get(format!("{base}/tasks/{task}")).bearer_auth(cfg.api_key.trim()).timeout(Duration::from_secs(30)).send().await {
            Ok(resp) => {
                let status = resp.status();
                let v: Value = resp.json().await.unwrap_or_default();
                if status.is_client_error() && status != reqwest::StatusCode::TOO_MANY_REQUESTS {
                    return Err(http_error(status, &v));
                }
                if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    consecutive_errs += 1;
                    if consecutive_errs >= 8 {
                        return Err(http_error(status, &v));
                    }
                } else {
                    consecutive_errs = 0;
                    match outcome(&v) {
                        Some(Ok(url)) => break url,
                        Some(Err(e)) => return Err(Error::ImageRejected(e)),
                        None => {}
                    }
                }
            }
            Err(e) => {
                consecutive_errs += 1;
                if consecutive_errs >= 8 {
                    return Err(Error::Msg(format!("APIMart 轮询任务连续失败：{}", e.without_url())));
                }
            }
        }
        if Instant::now() > deadline {
            return Err(Error::Msg(format!("APIMart 等了 {} 分钟还没画完（任务 {task}）", WAIT.as_secs() / 60)));
        }
    };

    // 结果图片链接来自第三方服务端：强制公网检查、逐跳重定向检查、限制大小并校验图片魔数
    let (bytes, _) = crate::tool::fetch_bytes_public(&url, MAX_DOWNLOAD_BYTES, Duration::from_secs(120), false).await.map_err(Error::Msg)?;
    let kind = ext(&bytes).ok_or_else(|| Error::Msg("APIMart 返回的文件不是有效的 PNG/JPEG/WebP 图片".into()))?;
    std::fs::create_dir_all(images_dir)?;
    let path = images_dir.join(format!("{}-{}.{kind}", uuid::Uuid::new_v4(), cfg.model));
    let temp = path.with_extension("partial");
    if let Err(error) = std::fs::write(&temp, &bytes).and_then(|_| std::fs::rename(&temp, &path)) {
        let _ = std::fs::remove_file(temp);
        return Err(error.into());
    }
    use base64::Engine;
    Ok(Image { path: path.display().to_string(), seed: 0, b64: base64::engine::general_purpose::STANDARD.encode(&bytes) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(size: &str, res: Option<&str>) -> ImageRequest {
        ImageRequest { prompt: "猫".into(), size: Some(size.into()), seed: None, refs: vec![], resolution: res.map(Into::into) }
    }

    #[test]
    fn body_follows_each_model() {
        let nano = body("gemini-nano-banana-2.1-ext", &req("832x1216", None), "2K", vec![]);
        assert_eq!(nano, json!({"model": "gemini-nano-banana-2.1-ext", "prompt": "猫", "n": 1, "size": "2:3", "resolution": "2K"}));
        let gpt = body("gpt-image-2-ext", &req("1344x768", Some("4k")), "2K", vec!["data:image/png;base64,AA".into()]);
        assert_eq!((gpt["size"].as_str(), gpt["resolution"].as_str()), (Some("16:9"), Some("4k")), "GPT Image 的清晰度是小写");
        assert_eq!(gpt["image_urls"], json!(["data:image/png;base64,AA"]));
        let sd = body("seedream-5-5", &req("768x1344", Some("4K")), "2K", vec![]);
        assert_eq!((sd["size"].as_str(), sd.get("resolution")), (Some("2160x3840"), None), "Seedream 的 4K 写像素");
        assert_eq!(body("seedream-5-5", &req("1024x1024", None), "1K", vec![])["resolution"], "1K");
        // 试画用的规格不在列表里：按方形画
        assert_eq!(body("seedream-5-5", &req("512x512", None), "2K", vec![])["size"], "1:1");
    }

    #[test]
    fn reads_task_status() {
        assert_eq!(outcome(&json!({"data": {"status": "processing"}})), None);
        let done = json!({"code": 200, "data": {"status": "completed", "result": {"images": [{"url": ["https://x/a.png"]}]}}});
        assert_eq!(outcome(&done), Some(Ok("https://x/a.png".into())));
        let failed = json!({"data": {"status": "failed", "error": {"message": "content_policy_violation"}}});
        assert_eq!(outcome(&failed), Some(Err("content_policy_violation".into())));
        assert_eq!(
            (ext(&[0xFF, 0xD8, 0xFF, 0]), ext(b"RIFF....WEBPVP8 "), ext(b"\x89PNG\r\n\x1a\n"), ext(b"<html>not image</html>")),
            (Some("jpg"), Some("webp"), Some("png"), None)
        );
    }
}
