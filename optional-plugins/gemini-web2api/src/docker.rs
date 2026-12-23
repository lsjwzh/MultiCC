//! Docker 容器托管：按名认领现有容器（接管的是从 compose 迁过来的那一个），不存在才按同一规格新建。
//!
//! 规格与原 compose.yaml 对齐：钉死镜像 digest、命名卷 /data、只读根文件系统、
//! 127.0.0.1 端口绑定、cap-drop ALL、日志轮转。新建时注入 --env-file，token 不进本进程参数日志。

use crate::config::Config;
use serde_json::{json, Value};
use std::process::Command;

fn run_docker(args: &[String]) -> Result<String, String> {
    let out = Command::new("docker")
        .args(args)
        .output()
        .map_err(|e| format!("找不到 docker 命令：{e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if out.status.success() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let brief: String = stderr.chars().take(300).collect();
    Err(format!(
        "docker {} 失败（exit {}）：{}",
        args.first().map(String::as_str).unwrap_or(""),
        out.status.code().unwrap_or(-1),
        brief
    ))
}

/// Docker 守护进程是否在跑，返回服务端版本。
pub fn daemon_ok() -> Result<String, String> {
    let version = run_docker(&["version".into(), "--format".into(), "{{.Server.Version}}".into()])?;
    let version = version.trim().to_string();
    if version.is_empty() {
        return Err("docker version 没返回服务端版本".to_string());
    }
    Ok(version)
}

pub fn image_present(cfg: &Config) -> bool {
    let args: Vec<String> = vec!["image".into(), "inspect".into(), cfg.image.clone()];
    run_docker(&args).is_ok()
}

/// 新建容器的参数（纯函数，方便单测）。与 compose.yaml 的既有规格逐项对齐。
pub fn create_args(cfg: &Config) -> Vec<String> {
    vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        cfg.container_name.clone(),
        "--restart".into(),
        "no".into(),
        "-p".into(),
        format!("{}:{}:{}", cfg.host, cfg.port, cfg.port),
        "-v".into(),
        format!("{}:/data", cfg.volume),
        "--read-only".into(),
        "--tmpfs".into(),
        "/tmp:size=64m,mode=1777".into(),
        "--cap-drop".into(),
        "ALL".into(),
        "--security-opt".into(),
        "no-new-privileges:true".into(),
        "--log-opt".into(),
        "max-size=5m".into(),
        "--log-opt".into(),
        "max-file=2".into(),
        "--env-file".into(),
        cfg.env_file.clone(),
        cfg.image.clone(),
        "--db".into(),
        "/data/gemini.db".into(),
        "--port".into(),
        cfg.port.to_string(),
    ]
}

/// 容器摘要；容器不存在返回 Ok(None)，docker 本身不可用返回 Err。
pub fn inspect_summary(cfg: &Config) -> Result<Option<Value>, String> {
    let args: Vec<String> = vec!["inspect".into(), cfg.container_name.clone()];
    let out = match run_docker(&args) {
        Ok(text) => text,
        Err(e) if e.contains("No such object") => return Ok(None),
        Err(e) => return Err(e),
    };
    let parsed: Value = serde_json::from_str(&out).map_err(|e| format!("docker inspect 输出不是 JSON：{e}"))?;
    let item = parsed.as_array().and_then(|a| a.first()).cloned().unwrap_or(Value::Null);
    let state = item.get("State").cloned().unwrap_or(Value::Null);
    Ok(Some(json!({
        "exists": true,
        "name": cfg.container_name,
        "status": state.get("Status").and_then(Value::as_str).unwrap_or(""),
        "running": state.get("Running").and_then(Value::as_bool).unwrap_or(false),
        "exitCode": state.get("ExitCode").and_then(Value::as_i64),
        "startedAt": state.get("StartedAt").and_then(Value::as_str).unwrap_or(""),
        "pid": state.get("Pid").and_then(Value::as_i64).unwrap_or(0),
        "health": state.get("Health").and_then(|h| h.get("Status")).and_then(Value::as_str).map(str::to_string),
        "image": item.get("Config").and_then(|c| c.get("Image")).and_then(Value::as_str).unwrap_or(""),
        "restartPolicy": item
            .get("HostConfig")
            .and_then(|h| h.get("RestartPolicy"))
            .and_then(|r| r.get("Name"))
            .and_then(Value::as_str)
            .unwrap_or(""),
    })))
}

/// 确保容器在跑：不存在就新建（规格见 create_args），停着就 start。
pub fn ensure_running(cfg: &Config) -> Result<Value, String> {
    match inspect_summary(cfg)? {
        None => {
            run_docker(&create_args(cfg))?;
        }
        Some(sum) => {
            if sum.get("running").and_then(Value::as_bool) != Some(true) {
                run_docker(&["start".into(), cfg.container_name.clone()])?;
            }
        }
    }
    inspect_summary(cfg)?.ok_or_else(|| "拉起后容器仍不存在".to_string())
}

/// 面板 start：不存在则新建，存在则 start。
pub fn start(cfg: &Config) -> Result<Value, String> {
    ensure_running(cfg)
}

pub fn stop(cfg: &Config) -> Result<Value, String> {
    if inspect_summary(cfg)?.is_none() {
        return Ok(json!({ "exists": false, "running": false }));
    }
    run_docker(&["stop".into(), "-t".into(), "10".into(), cfg.container_name.clone()])?;
    Ok(inspect_summary(cfg)?.unwrap_or_else(|| json!({ "exists": false, "running": false })))
}

pub fn restart(cfg: &Config) -> Result<Value, String> {
    if inspect_summary(cfg)?.is_none() {
        return ensure_running(cfg);
    }
    run_docker(&["restart".into(), "-t".into(), "10".into(), cfg.container_name.clone()])?;
    inspect_summary(cfg)?.ok_or_else(|| "重启后容器不存在".to_string())
}

/// 容器日志最后 n 行（stdout 与 stderr 合并；单行截断，避免面板被长行撑爆）。
pub fn logs(cfg: &Config, tail: usize) -> Result<Vec<String>, String> {
    let out = Command::new("docker")
        .args(["logs", "--tail", &tail.to_string(), &cfg.container_name])
        .output()
        .map_err(|e| format!("找不到 docker 命令：{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let brief: String = stderr.chars().take(300).collect();
        return Err(format!("docker logs 失败：{brief}"));
    }
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.chars().take(300).collect())
        .collect();
    let start = lines.len().saturating_sub(tail);
    Ok(lines[start..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn create_args_match_compose_spec() {
        let cfg = Config::default_for(Path::new("/tmp/x"));
        let args = create_args(&cfg);
        let joined = args.join(" ");
        assert!(joined.contains("--name gemini-web2api"), "{joined}");
        assert!(joined.contains("-p 127.0.0.1:8083:8083"), "{joined}");
        assert!(joined.contains("-v gemini-web2api-data:/data"), "{joined}");
        assert!(joined.contains("--read-only"), "{joined}");
        assert!(joined.contains("--cap-drop ALL"), "{joined}");
        assert!(joined.contains("--restart no"), "{joined}");
        assert!(joined.contains("--env-file"), "{joined}");
        assert!(joined.contains("ghcr.io/zexadev/gemini-web2api-go:v4.37.0@sha256:"), "{joined}");
        assert!(joined.contains("--db /data/gemini.db --port 8083"), "{joined}");
    }
}
