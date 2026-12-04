use super::{discovery, error_json, express, RequestCtx};
use crate::app::App;
use axum::{body::Body, http::Response};
use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const TIMEOUT: Duration = Duration::from_secs(20);
const OUTPUT_LIMIT: u64 = 4 * 1024 * 1024;

pub(super) async fn handle(app: &App, ctx: &RequestCtx, id: &str, body: &Value) -> Response<Body> {
    let Some(command) = body["command"].as_str().filter(|s| !s.is_empty()) else {
        return error_json(ctx, 400, "缺少 command");
    };
    let roots = discovery::roots(app);
    let name = id.to_owned();
    let found = tokio::task::spawn_blocking(move || discovery::find(&roots, &name)).await;
    let plugin = match found {
        Ok(Some(plugin)) => plugin,
        Ok(None) => return error_json(ctx, 404, &format!("插件 {id} 不存在")),
        Err(e) => return error_json(ctx, 500, &e.to_string()),
    };
    if !command.as_bytes()[0].is_ascii_alphabetic()
        || !command
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return error_json(ctx, 400, "命令名不合法");
    }
    if !discovery::items(&plugin.manifest["commands"])
        .iter()
        .any(|c| c == command)
    {
        return error_json(
            ctx,
            400,
            &format!("命令 {command} 不在插件 {id} 的白名单里"),
        );
    }
    let input = if body["input"].is_null() {
        json!({})
    } else {
        body["input"].clone()
    };
    if plugin.manifest["engine"]["resident"] == true {
        return match app
            .channels
            .request(id, json!({"command":command,"input":input}), "run", TIMEOUT)
            .await
        {
            Ok(reply) if reply["ok"] == true => express::json(ctx, 200, &data(&reply), &[]),
            Ok(reply) => {
                let error = discovery::limited(&reply["error"], 2000);
                error_json(
                    ctx,
                    400,
                    if error.is_empty() {
                        "插件命令失败"
                    } else {
                        &error
                    },
                )
            }
            Err((status, error)) => error_json(ctx, status, error),
        };
    }
    let Some(binary) = plugin.binary else {
        return error_json(
            ctx,
            503,
            &format!("插件 {id} 的二进制不可用（{}）", discovery::MISSING_BINARY),
        );
    };
    let mut child = match Command::new(binary)
        .arg(command)
        .current_dir(&app.package_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return error_json(ctx, 500, &format!("插件进程出错：{e}")),
    };
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap().take(OUTPUT_LIMIT + 1);
    let input = serde_json::to_vec(&input).expect("serializable JSON input");
    let wait = async {
        let send = async move {
            let _ = stdin.write_all(&input).await;
        };
        let receive = async move {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).await?;
            Ok::<_, std::io::Error>(bytes)
        };
        let (_, bytes) = tokio::join!(send, receive);
        let bytes = bytes?;
        if bytes.len() as u64 > OUTPUT_LIMIT {
            return Ok((None, bytes));
        }
        Ok::<_, std::io::Error>((child.wait().await?.code(), bytes))
    };
    match tokio::time::timeout(TIMEOUT, wait).await {
        Err(_) => {
            let _ = child.kill().await;
            error_json(ctx, 504, &format!("插件命令 {command} 超时（20s）"))
        }
        Ok(Err(e)) => error_json(ctx, 500, &format!("插件进程出错：{e}")),
        Ok(Ok((_, bytes))) if bytes.len() as u64 > OUTPUT_LIMIT => {
            let _ = child.kill().await;
            error_json(ctx, 502, "插件输出超过限制")
        }
        Ok(Ok((status, bytes))) => {
            let content = String::from_utf8_lossy(&bytes);
            let code = status.map_or_else(|| "null".to_owned(), |c| c.to_string());
            if content.trim().is_empty() {
                return error_json(ctx, 502, &format!("插件没有返回结果（退出码 {code}）"));
            }
            match serde_json::from_str::<Value>(&content) {
                Ok(reply) if reply["ok"] == true => express::json(ctx, 200, &data(&reply), &[]),
                Ok(reply) => express::json(
                    ctx,
                    400,
                    &json!({"error":discovery::fallback(&reply["error"], json!(format!("插件命令失败（退出码 {code}）")))}),
                    &[],
                ),
                Err(_) => error_json(ctx, 502, "插件输出不是 JSON"),
            }
        }
    }
}

fn data(reply: &Value) -> Value {
    if reply["data"].is_null() {
        json!({})
    } else {
        reply["data"].clone()
    }
}
