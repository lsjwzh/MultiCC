//! 插件内置 HTTP 转发：监听本机端口，把请求逐条转发到 Web2API 上游（127.0.0.1:8083）。
//!
//! 客户端改走这里（直连本机端口，或经网关服务路由 /services/gemini-web2api/ 进来）之后，
//! 请求路径是 客户端 → 本插件转发 → 本地服务进程。本插件不做鉴权改写：Authorization 等
//! 端到端头原样透传，Web2API 自己的 API_KEY / ADMIN_TOKEN 鉴权照常工作；只替换逐跳头
//! （Host / Content-Length / Connection 等），并加 X-Forwarded-For 与转发标识。
//!
//! 实现约束（只用 std）：
//! - 请求体：支持 Content-Length 与 chunked 解码（上限 32 MiB），转发时重写 Content-Length；
//! - 响应体：一律流式透传，支持 SSE。chunked 上游逐块解码再逐块编码下发并及时 flush；
//!   定长上游按长度拷贝；无长度上游读到 EOF 为止；不做整包缓冲，避免流式对话被憋住。
//! - 每条连接只服务一个请求（Connection: close），简单可靠；上游同样发 Connection: close。
//! - 监听只绑 127.0.0.1，不对局域网开放；上游不可用时返回 502 JSON。
//! - `GET /__multicc_plugin_health` 是转发器自检路径，不访问上游。

use crate::log;
use crate::supervisor::Shared;
use serde_json::json;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

pub const HEALTH_PATH: &str = "/__multicc_plugin_health";
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_REQUEST_BODY: usize = 32 * 1024 * 1024;
const MAX_CHUNK: usize = 16 * 1024 * 1024;
const UPSTREAM_READ_TIMEOUT: Duration = Duration::from_secs(900);
const RESPONSES_SSE_KEEPALIVE_EVENT: &[u8] =
    b"event: keepalive\ndata: {\"type\":\"keepalive\"}\n\n";

fn is_hop_by_hop(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "connection"
            | "proxy-connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "proxy-authorization"
            | "proxy-authenticate"
    )
}

/// 归一化请求目标：origin-form 原样；absolute-form（http://host/path）只取 path 部分；
/// OPTIONS * 归一到 /；缺前导斜杠补上。
fn normalize_target(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() || raw == "*" {
        return "/".to_string();
    }
    if let Some(rest) = raw.strip_prefix("http://").or_else(|| raw.strip_prefix("https://")) {
        return match rest.find('/') {
            Some(idx) => rest[idx..].to_string(),
            None => "/".to_string(),
        };
    }
    if raw.starts_with('/') {
        raw.to_string()
    } else {
        format!("/{raw}")
    }
}

fn parse_chunk_size_raw(line: &str) -> Result<u64, String> {
    let token = line.trim().split(';').next().unwrap_or("").trim();
    if token.is_empty() {
        return Err("chunk 尺寸行为空".to_string());
    }
    u64::from_str_radix(token, 16).map_err(|_| format!("chunk 尺寸不是十六进制：{token}"))
}

fn parse_chunk_size(line: &str) -> Result<usize, String> {
    let value = parse_chunk_size_raw(line)?;
    if value > usize::MAX as u64 {
        return Err(format!("chunk 尺寸溢出：{value}"));
    }
    let value = value as usize;
    if value > MAX_CHUNK {
        return Err(format!("单个 chunk 过大（{value} 字节）"));
    }
    Ok(value)
}

/// 读走 chunk 数据后的行尾（CRLF 或单个 LF）。
fn consume_chunk_line_end<R: BufRead>(reader: &mut R) -> Result<(), String> {
    let mut one = [0u8; 1];
    reader.read_exact(&mut one).map_err(|e| format!("读 chunk 行尾失败：{e}"))?;
    if one[0] == b'\n' {
        return Ok(());
    }
    if one[0] == b'\r' {
        let mut two = [0u8; 1];
        reader.read_exact(&mut two).map_err(|e| format!("读 chunk 行尾失败：{e}"))?;
        if two[0] == b'\n' {
            return Ok(());
        }
    }
    Err("chunk 数据后没有合法行尾".to_string())
}

/// 把 chunked 请求体（或测试输入）完整读成字节（带上限），读到终止 chunk 与尾部头结束为止。
fn read_chunked_body<R: BufRead>(reader: &mut R, cap: usize) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| format!("读 chunk 尺寸失败：{e}"))?;
        if n == 0 {
            return Err("chunked 提前结束（EOF）".to_string());
        }
        let size = parse_chunk_size(&line)?;
        if size == 0 {
            // 尾部头：读到空行或 EOF。
            loop {
                line.clear();
                let m = reader.read_line(&mut line).map_err(|e| format!("读 chunk 尾部失败：{e}"))?;
                if m == 0 || line.trim().is_empty() {
                    break;
                }
            }
            return Ok(out);
        }
        if out.len() + size > cap {
            return Err("请求体超过转发上限（32 MiB）".to_string());
        }
        let start = out.len();
        out.resize(start + size, 0);
        reader.read_exact(&mut out[start..]).map_err(|e| format!("读 chunk 数据失败：{e}"))?;
        consume_chunk_line_end(reader)?;
    }
}

fn is_responses_sse(target_path: &str, resp_headers: &[(String, String)]) -> bool {
    let is_responses_path = target_path == "/v1/responses"
        || target_path.ends_with("/v1/responses")
        || target_path == "/responses";
    let is_event_stream = header_value(resp_headers, "content-type")
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"));
    is_responses_path && is_event_stream
}

fn push_tail_bytes(tail: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.len() >= 4 {
        tail.clear();
        tail.extend_from_slice(&bytes[bytes.len() - 4..]);
    } else {
        let keep = 4usize.saturating_sub(bytes.len());
        if tail.len() > keep {
            let drain = tail.len() - keep;
            tail.drain(..drain);
        }
        tail.extend_from_slice(bytes);
    }
}

fn ends_sse_frame(bytes: &[u8]) -> bool {
    bytes.ends_with(b"\n\n") || bytes.ends_with(b"\r\n\r\n")
}

/// 判断一个完整 SSE 帧是否纯由注释保活行（如 `: ping\n\n`）组成。
/// Responses API 客户端（如 Codex `eventsource-stream`）会丢弃 `:` 注释行而不重置
/// `stream_idle_timeout_ms`；在帧边界把它转换成标准 `keepalive` 事件即可真正保活。
fn is_sse_comment_keepalive_frame(frame: &[u8]) -> bool {
    if !ends_sse_frame(frame) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(frame) else {
        return false;
    };
    let mut saw_comment = false;
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(':') {
            return false;
        }
        saw_comment = true;
    }
    saw_comment
}

/// 流式转发 chunked 上游响应：逐块解码、逐块编码下发、及时 flush（SSE 不被缓冲）。
/// 块大小以尺寸行声明为准、按声明长度分片拷贝，不整包进内存、不设请求侧的单块上限；
/// 终止块（0）必须原样下发——只靠 EOF 收尾会被严格客户端判为提前截断（IncompleteRead）。
fn stream_chunked_response<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    rewrite_responses_keepalive: bool,
) -> Result<u64, String> {
    let mut total: u64 = 0;
    let mut line = String::new();
    let mut buf = [0u8; 8192];
    let mut tail: Vec<u8> = Vec::with_capacity(4);
    let mut at_frame_boundary = true;
    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| format!("读上游 chunk 尺寸失败：{e}"))?;
        if n == 0 {
            return Err("上游 chunked 响应提前结束（EOF）".to_string());
        }
        let size = parse_chunk_size_raw(&line)?;
        if size == 0 {
            loop {
                line.clear();
                let m = reader.read_line(&mut line).map_err(|e| format!("读上游尾部失败：{e}"))?;
                if m == 0 || line.trim().is_empty() {
                    break;
                }
            }
            writer.write_all(b"0\r\n\r\n").map_err(|e| format!("写回客户端失败：{e}"))?;
            writer.flush().map_err(|e| format!("刷回客户端失败：{e}"))?;
            return Ok(total);
        }
        if rewrite_responses_keepalive && at_frame_boundary && size <= 64 {
            let len = size as usize;
            let mut small = [0u8; 64];
            reader
                .read_exact(&mut small[..len])
                .map_err(|e| format!("读上游 chunk 失败：{e}"))?;
            consume_chunk_line_end(reader)?;
            push_tail_bytes(&mut tail, &small[..len]);
            at_frame_boundary = ends_sse_frame(&tail);
            let out_slice = if is_sse_comment_keepalive_frame(&small[..len]) {
                RESPONSES_SSE_KEEPALIVE_EVENT
            } else {
                &small[..len]
            };
            writer
                .write_all(format!("{:x}\r\n", out_slice.len()).as_bytes())
                .map_err(|e| format!("写回客户端失败：{e}"))?;
            writer.write_all(out_slice).map_err(|e| format!("写回客户端失败：{e}"))?;
            writer.write_all(b"\r\n").map_err(|e| format!("写回客户端失败：{e}"))?;
            writer.flush().map_err(|e| format!("刷回客户端失败：{e}"))?;
            total = total.saturating_add(out_slice.len() as u64);
            continue;
        }
        writer
            .write_all(format!("{size:x}\r\n").as_bytes())
            .map_err(|e| format!("写回客户端失败：{e}"))?;
        let mut remaining = size;
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let read = reader.read(&mut buf[..want]).map_err(|e| format!("读上游 chunk 失败：{e}"))?;
            if read == 0 {
                return Err("上游 chunked 响应提前结束（EOF）".to_string());
            }
            if rewrite_responses_keepalive {
                push_tail_bytes(&mut tail, &buf[..read]);
            }
            writer.write_all(&buf[..read]).map_err(|e| format!("写回客户端失败：{e}"))?;
            writer.flush().map_err(|e| format!("刷回客户端失败：{e}"))?;
            remaining -= read as u64;
        }
        if rewrite_responses_keepalive {
            at_frame_boundary = ends_sse_frame(&tail);
        }
        consume_chunk_line_end(reader)?;
        writer.write_all(b"\r\n").map_err(|e| format!("写回客户端失败：{e}"))?;
        writer.flush().map_err(|e| format!("刷回客户端失败：{e}"))?;
        total = total.saturating_add(size);
    }
}

/// 读 HTTP 头块（首行 + 头行），skip_leading_empty 时跳过请求行前的空行。
/// 返回原始行（不含行尾）；对面直接 EOF 且没有任何行时返回空 vec。
fn read_head_lines<R: BufRead>(reader: &mut R, skip_leading_empty: bool) -> Result<Vec<String>, String> {
    let mut lines: Vec<String> = Vec::new();
    let mut total: usize = 0;
    let mut raw = String::new();
    loop {
        raw.clear();
        let n = reader.read_line(&mut raw).map_err(|e| format!("读 HTTP 头失败：{e}"))?;
        if n == 0 {
            break;
        }
        total += n;
        if total > MAX_HEADER_BYTES {
            return Err("HTTP 头超过 64 KiB 上限".to_string());
        }
        let trimmed = raw.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if lines.is_empty() && skip_leading_empty {
                continue;
            }
            break;
        }
        lines.push(trimmed.to_string());
    }
    Ok(lines)
}

/// 解析头行（续行并入上一头），返回 (原名, 值) 列表。
fn parse_header_lines(lines: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in lines {
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            let extra = line.trim().to_string();
            if !extra.is_empty() {
                let last = out.last_mut().unwrap();
                if !last.1.is_empty() {
                    last.1.push(' ');
                }
                last.1.push_str(&extra);
            }
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_string();
            if !name.is_empty() && !name.contains(char::is_whitespace) {
                out.push((name, value.trim().to_string()));
            }
        }
    }
    out
}

fn header_value<'a>(headers: &'a [(String, String)], lower_name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(lower_name)).map(|(_, v)| v.as_str())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Framing {
    PreserveLength,
    Chunked,
    NoBody,
}

fn send_response_head<W: Write>(
    writer: &mut W,
    status_line: &str,
    headers: &[(String, String)],
    framing: Framing,
) -> Result<(), String> {
    let mut head = String::new();
    head.push_str(status_line);
    head.push_str("\r\n");
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if is_hop_by_hop(&lower) {
            continue;
        }
        if framing == Framing::Chunked && lower == "content-length" {
            continue;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if framing == Framing::Chunked {
        head.push_str("Transfer-Encoding: chunked\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    writer.write_all(head.as_bytes()).map_err(|e| format!("写响应头失败：{e}"))?;
    writer.flush().map_err(|e| format!("刷响应头失败：{e}"))?;
    Ok(())
}

fn send_simple_json<W: Write>(writer: &mut W, status: u16, reason: &str, payload: &serde_json::Value) {
    let body = payload.to_string();
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = writer.write_all(head.as_bytes());
    let _ = writer.write_all(body.as_bytes());
    let _ = writer.flush();
}

fn copy_exact_n<R: Read, W: Write>(reader: &mut R, writer: &mut W, mut remaining: usize) -> Result<(), String> {
    let mut buf = [0u8; 8192];
    while remaining > 0 {
        let want = remaining.min(buf.len());
        let n = reader.read(&mut buf[..want]).map_err(|e| format!("读上游响应失败：{e}"))?;
        if n == 0 {
            return Err("上游响应提前结束（EOF）".to_string());
        }
        writer.write_all(&buf[..n]).map_err(|e| format!("写回客户端失败：{e}"))?;
        writer.flush().map_err(|e| format!("刷回客户端失败：{e}"))?;
        remaining -= n;
    }
    Ok(())
}

fn stream_until_eof_chunked<R: Read, W: Write>(reader: &mut R, writer: &mut W) -> Result<(), String> {
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("读上游响应失败：{e}"))?;
        if n == 0 {
            break;
        }
        writer.write_all(format!("{n:x}\r\n").as_bytes()).map_err(|e| format!("写回客户端失败：{e}"))?;
        writer.write_all(&buf[..n]).map_err(|e| format!("写回客户端失败：{e}"))?;
        writer.write_all(b"\r\n").map_err(|e| format!("写回客户端失败：{e}"))?;
        writer.flush().map_err(|e| format!("刷回客户端失败：{e}"))?;
    }
    writer.write_all(b"0\r\n\r\n").map_err(|e| format!("写回客户端失败：{e}"))?;
    writer.flush().map_err(|e| format!("刷回客户端失败：{e}"))
}

fn handle_connection(stream: TcpStream, peer: std::net::SocketAddr, shared: Arc<Shared>) {
    let cfg = shared.config();
    // macOS / BSD 上 accept(2) 产出的连接会继承监听套接字的 O_NONBLOCK；
    // 必须显式切回阻塞模式，否则大请求体分片到达或下行慢网背压时会立即触发 EAGAIN (os error 35)，
    // 且 set_read_timeout / set_write_timeout 在非阻塞套接字上不生效。
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
    let mut writer = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    let mut reader = BufReader::with_capacity(8192, stream);

    let head = match read_head_lines(&mut reader, true) {
        Ok(lines) if !lines.is_empty() => lines,
        Ok(_) => return,
        Err(e) => {
            send_simple_json(&mut writer, 400, "Bad Request", &json!({ "error": e }));
            return;
        }
    };
    let parts: Vec<&str> = head[0].split_whitespace().collect();
    if parts.len() < 3 {
        send_simple_json(&mut writer, 400, "Bad Request", &json!({ "error": "请求行不合法" }));
        return;
    }
    let method = parts[0].to_string();
    if method == "CONNECT" {
        send_simple_json(&mut writer, 501, "Not Implemented", &json!({ "error": "转发器不支持 CONNECT 隧道" }));
        return;
    }
    let target = normalize_target(parts[1]);
    let headers = parse_header_lines(&head[1..]);

    // 转发器自检路径：不访问上游。
    let target_path = target.split('?').next().unwrap_or("/");
    if method == "GET" && target_path == HEALTH_PATH {
        send_simple_json(
            &mut writer,
            200,
            "OK",
            &json!({
                "ok": true,
                "plugin": crate::PLUGIN_ID,
                "version": crate::VERSION,
                "forwardPort": cfg.forward_port,
                "upstream": cfg.service_base_url(),
            }),
        );
        return;
    }

    if let Some(expect) = header_value(&headers, "expect") {
        if expect.to_ascii_lowercase().contains("100-continue") {
            let _ = writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
            let _ = writer.flush();
        }
    }

    // 请求体：chunked 解码或定长读取（无此两者视为无体）。
    let body: Vec<u8> = if header_value(&headers, "transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        match read_chunked_body(&mut reader, MAX_REQUEST_BODY) {
            Ok(bytes) => bytes,
            Err(e) => {
                send_simple_json(&mut writer, 400, "Bad Request", &json!({ "error": e }));
                return;
            }
        }
    } else if let Some(len_text) = header_value(&headers, "content-length") {
        match len_text.trim().parse::<usize>() {
            Ok(size) if size <= MAX_REQUEST_BODY => {
                let mut buf = vec![0u8; size];
                match reader.read_exact(&mut buf) {
                    Ok(()) => buf,
                    Err(e) => {
                        send_simple_json(&mut writer, 400, "Bad Request", &json!({ "error": format!("读请求体失败：{e}") }));
                        return;
                    }
                }
            }
            Ok(_) => {
                send_simple_json(&mut writer, 413, "Payload Too Large", &json!({ "error": "请求体超过转发上限（32 MiB）" }));
                return;
            }
            Err(_) => {
                send_simple_json(&mut writer, 400, "Bad Request", &json!({ "error": "Content-Length 不合法" }));
                return;
            }
        }
    } else {
        Vec::new()
    };

    // 连接上游（逐个已解析地址试，5 秒连接超时）。
    let upstream_host = cfg.host.clone();
    let upstream_port = cfg.port.min(65535) as u16;
    let mut upstream: Option<TcpStream> = None;
    let mut last_err = String::new();
    match (upstream_host.as_str(), upstream_port).to_socket_addrs() {
        Ok(addrs) => {
            for addr in addrs {
                match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
                    Ok(s) => {
                        upstream = Some(s);
                        break;
                    }
                    Err(e) => last_err = e.to_string(),
                }
            }
        }
        Err(e) => last_err = e.to_string(),
    }
    let mut upstream = match upstream {
        Some(s) => s,
        None => {
            log::throttled(
                "forward-upstream",
                &format!("转发连不上上游 {}：{last_err}", cfg.service_base_url()),
                Duration::from_secs(60),
            );
            send_simple_json(
                &mut writer,
                502,
                "Bad Gateway",
                &json!({ "error": "转发失败：连不上 Web2API 上游" }),
            );
            return;
        }
    };
    let _ = upstream.set_read_timeout(Some(UPSTREAM_READ_TIMEOUT));
    let _ = upstream.set_write_timeout(Some(Duration::from_secs(120)));

    // 组装并发送上游请求：逐跳头剔除，长度与连接重写，透传其余端到端头。
    let mut request_head = String::new();
    request_head.push_str(&format!("{method} {target} HTTP/1.1\r\n"));
    request_head.push_str(&format!("Host: {}:{}\r\n", upstream_host, upstream_port));
    for (name, value) in &headers {
        let lower = name.to_ascii_lowercase();
        if is_hop_by_hop(&lower) || lower == "host" || lower == "content-length" || lower == "expect" {
            continue;
        }
        request_head.push_str(&format!("{name}: {value}\r\n"));
    }
    request_head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    request_head.push_str("Connection: close\r\n");
    request_head.push_str(&format!("X-Forwarded-For: {}\r\n", peer.ip()));
    request_head.push_str(&format!("X-MultiCC-Plugin-Forward: {}\r\n", crate::PLUGIN_ID));
    request_head.push_str("\r\n");
    if upstream.write_all(request_head.as_bytes()).is_err() || upstream.write_all(&body).is_err() {
        send_simple_json(
            &mut writer,
            502,
            "Bad Gateway",
            &json!({ "error": "转发失败：写上游请求失败" }),
        );
        return;
    }
    let _ = upstream.flush();

    // 读上游响应头并流式下行。
    let mut up_reader = BufReader::with_capacity(8192, match upstream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let resp_head = match read_head_lines(&mut up_reader, false) {
        Ok(lines) if !lines.is_empty() => lines,
        _ => {
            send_simple_json(
                &mut writer,
                502,
                "Bad Gateway",
                &json!({ "error": "转发失败：上游没有返回响应" }),
            );
            return;
        }
    };
    let status_line = resp_head[0].clone();
    let status_code: u32 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(502);
    let resp_headers = parse_header_lines(&resp_head[1..]);
    let no_body = method == "HEAD" || status_code == 204 || status_code == 304 || (100..200).contains(&status_code);
    if no_body {
        let _ = send_response_head(&mut writer, &status_line, &resp_headers, Framing::NoBody);
        return;
    }
    let chunked = header_value(&resp_headers, "transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    if chunked {
        if send_response_head(&mut writer, &status_line, &resp_headers, Framing::Chunked).is_err() {
            return;
        }
        let rewrite_keepalive = is_responses_sse(target_path, &resp_headers);
        if let Err(e) = stream_chunked_response(&mut up_reader, &mut writer, rewrite_keepalive) {
            log::throttled("forward-stream", &format!("转发响应流中断：{e}"), Duration::from_secs(60));
        }
        return;
    }
    if let Some(len_text) = header_value(&resp_headers, "content-length") {
        match len_text.trim().parse::<usize>() {
            Ok(size) => {
                if send_response_head(&mut writer, &status_line, &resp_headers, Framing::PreserveLength).is_err() {
                    return;
                }
                let _ = copy_exact_n(&mut up_reader, &mut writer, size);
            }
            Err(_) => {
                if send_response_head(&mut writer, &status_line, &resp_headers, Framing::Chunked).is_err() {
                    return;
                }
                let _ = stream_until_eof_chunked(&mut up_reader, &mut writer);
            }
        }
        return;
    }
    if send_response_head(&mut writer, &status_line, &resp_headers, Framing::Chunked).is_err() {
        return;
    }
    let _ = stream_until_eof_chunked(&mut up_reader, &mut writer);
}

/// 监听探针：确认是本插件进程在 127.0.0.1:port 上在听。只做 TCP 建连不够——
/// 端口被别的进程占用时建连也会成功，那样网关路由会指向外来进程，把带
/// Authorization 的请求送错地方。所以请求一次自检路径并校验返回体里的插件 id。
pub fn listening(port: u32) -> bool {
    let port = port.min(65535) as u16;
    let addr = match ("127.0.0.1", port).to_socket_addrs() {
        Ok(mut addrs) => match addrs.next() {
            Some(a) => a,
            None => return false,
        },
        Err(_) => return false,
    };
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let request = format!("GET {HEALTH_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut raw: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() >= 16384 {
                    break;
                }
            }
            Err(_) => return false,
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let status_ok = text.lines().next().map(|l| l.contains(" 200 ")).unwrap_or(false);
    status_ok && text.contains("\"plugin\"") && text.contains(crate::PLUGIN_ID)
}

/// 转发线程主循环：按当前配置维持监听（启用/端口变化即重绑），只绑 127.0.0.1。
pub fn run(shared: Arc<Shared>) {
    let mut current: Option<(u16, TcpListener)> = None;
    loop {
        if shared.stopping.load(Ordering::SeqCst) {
            break;
        }
        let cfg = shared.config();
        let desired: Option<u16> = if cfg.forward_enabled && cfg.forward_port > 0 {
            Some(cfg.forward_port.min(65535) as u16)
        } else {
            None
        };
        if let Some((bound_port, _)) = &current {
            if desired != Some(*bound_port) {
                log::info(&format!("转发监听停止（127.0.0.1:{bound_port}）"));
                current = None;
            }
        }
        if desired.is_some() && current.is_none() {
            let port = desired.unwrap();
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(listener) => {
                    let _ = listener.set_nonblocking(true);
                    log::info(&format!(
                        "转发监听启动 http://127.0.0.1:{port} -> {}",
                        cfg.service_base_url()
                    ));
                    current = Some((port, listener));
                }
                Err(e) => {
                    log::throttled(
                        "forward-bind",
                        &format!("转发端口 127.0.0.1:{port} 绑定失败：{e}"),
                        Duration::from_secs(60),
                    );
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            }
        }
        match &current {
            Some((_, listener)) => match listener.accept() {
                Ok((stream, peer)) => {
                    let _ = stream.set_nonblocking(false);
                    let sh = shared.clone();
                    std::thread::spawn(move || handle_connection(stream, peer, sh));
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    log::throttled(
                        "forward-accept",
                        &format!("转发 accept 失败：{e}"),
                        Duration::from_secs(60),
                    );
                    std::thread::sleep(Duration::from_millis(200));
                }
            },
            None => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    log::info("转发监听线程退出");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn normalize_targets() {
        assert_eq!(normalize_target("/v1/models?x=1"), "/v1/models?x=1");
        assert_eq!(normalize_target("http://127.0.0.1:8083/v1/models"), "/v1/models");
        assert_eq!(normalize_target("https://example.com"), "/");
        assert_eq!(normalize_target("*"), "/");
        assert_eq!(normalize_target("v1/chat"), "/v1/chat");
        assert_eq!(normalize_target(""), "/");
    }

    #[test]
    fn chunked_body_decodes_and_caps() {
        let mut input = Cursor::new(b"5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\nX-T: 1\r\n\r\n".to_vec());
        let body = read_chunked_body(&mut input, 1024).unwrap();
        assert_eq!(body, b"hello world");
        let mut big = Cursor::new(b"a\r\n0123456789\r\n0\r\n\r\n".to_vec());
        assert!(read_chunked_body(&mut big, 4).unwrap_err().contains("上限"));
        assert_eq!(parse_chunk_size("1f;foo=bar"), Ok(31));
        assert!(parse_chunk_size("zz").is_err());
    }

    #[test]
    fn streamed_chunked_response_has_terminal_chunk() {
        // 终止块必须下发：只靠连接 EOF 收尾会被严格客户端判为提前截断。
        let mut input = Cursor::new(b"5\r\nhello\r\n0\r\nX-T: 1\r\n\r\n".to_vec());
        let mut out: Vec<u8> = Vec::new();
        let total = stream_chunked_response(&mut input, &mut out, false).unwrap();
        assert_eq!(total, 5);
        assert_eq!(out, b"5\r\nhello\r\n0\r\n\r\n".to_vec());
    }

    #[test]
    fn streamed_chunked_response_handles_large_chunk() {
        // 超过请求侧单块上限的大响应块（大图 base64 等）也必须完整透传、不截断。
        let size = MAX_CHUNK + 5;
        let mut input = format!("{size:x}\r\n").into_bytes();
        input.extend(std::iter::repeat(b'a').take(size));
        input.extend(b"\r\n0\r\n\r\n");
        let expected = input.clone();
        let mut reader = Cursor::new(input);
        let mut out: Vec<u8> = Vec::new();
        let total = stream_chunked_response(&mut reader, &mut out, false).unwrap();
        assert_eq!(total as usize, size);
        assert_eq!(out, expected);
    }

    #[test]
    fn parse_chunk_size_caps_request_side_only() {
        assert!(parse_chunk_size(&format!("{:x}", MAX_CHUNK + 1)).is_err());
        assert_eq!(parse_chunk_size_raw(&format!("{:x}", MAX_CHUNK + 1)).unwrap(), (MAX_CHUNK + 1) as u64);
    }

    #[test]
    fn listening_verifies_plugin_health() {
        use std::io::{Read as _, Write as _};
        // 假进程占用端口回普通 200：建连成功但自检不通过，不能算本插件在监听。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port() as u32;
        let agent = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
            }
        });
        assert!(!listening(port));
        let _ = agent.join();
        // 本插件自检响应：校验通过。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port() as u32;
        let body = format!("{{\"ok\":true,\"plugin\":\"{}\"}}", crate::PLUGIN_ID);
        let agent = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                let _ = s.write_all(resp.as_bytes());
            }
        });
        assert!(listening(port));
        let _ = agent.join();
        // 没人监听的端口：false。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port() as u32;
        drop(listener);
        assert!(!listening(port));
    }

    #[test]
    fn chunked_request_headers_filtered() {
        let headers = parse_header_lines(&[
            "Host: 127.0.0.1:18083".to_string(),
            "Connection: keep-alive".to_string(),
            "Authorization: Bearer x".to_string(),
            "Content-Length: 5".to_string(),
            "Transfer-Encoding: chunked".to_string(),
            "X-Custom: a".to_string(),
            " folded".to_string(),
        ]);
        let kept: Vec<String> = headers
            .iter()
            .filter(|(n, _)| {
                let lower = n.to_ascii_lowercase();
                !is_hop_by_hop(&lower) && lower != "host" && lower != "content-length" && lower != "expect"
            })
            .map(|(n, v)| format!("{n}: {v}"))
            .collect();
        assert_eq!(kept, vec!["Authorization: Bearer x".to_string(), "X-Custom: a folded".to_string()]);
    }

    #[test]
    fn nonblocking_listener_forwards_large_fragmented_request_body() {
        use std::io::{Read as _, Write as _};
        // 复现 macOS/BSD 上非阻塞 TcpListener accept 后子连接继承 O_NONBLOCK 的场景：
        // 512 KiB 请求体拆成多段带间隔写入，转发器必须完整阻塞读取并原样送到上游，不能报 os error 35。
        let upstream_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_port = upstream_listener.local_addr().unwrap().port();
        let body_size: usize = 512 * 1024;

        let upstream_thread = std::thread::spawn(move || {
            let (mut up_conn, _) = upstream_listener.accept().unwrap();
            up_conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut reader = BufReader::new(up_conn.try_clone().unwrap());
            let head = read_head_lines(&mut reader, true).unwrap();
            let headers = parse_header_lines(&head[1..]);
            let len: usize = header_value(&headers, "content-length").unwrap().parse().unwrap();
            let mut received = vec![0u8; len];
            reader.read_exact(&mut received).unwrap();
            assert_eq!(received.len(), body_size);
            assert!(received.iter().all(|&b| b == b'x'));
            let resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
            up_conn.write_all(resp).unwrap();
            up_conn.flush().unwrap();
        });

        let tmp_dir = std::env::temp_dir().join(format!("gw2api-proxy-nb-{}", std::process::id()));
        let mut cfg = crate::config::Config::default_for(&tmp_dir);
        cfg.host = "127.0.0.1".to_string();
        cfg.port = upstream_port as u32;
        let shared = Arc::new(Shared::new(tmp_dir, cfg, None));

        let forward_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        forward_listener.set_nonblocking(true).unwrap();
        let forward_addr = forward_listener.local_addr().unwrap();

        let sh = shared.clone();
        let forward_thread = std::thread::spawn(move || loop {
            match forward_listener.accept() {
                Ok((stream, peer)) => {
                    handle_connection(stream, peer, sh);
                    break;
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        });

        let mut client = TcpStream::connect(forward_addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let req_head = format!(
            "POST /v1/responses HTTP/1.1\r\nHost: {forward_addr}\r\nContent-Type: application/json\r\nContent-Length: {body_size}\r\nConnection: close\r\n\r\n"
        );
        client.write_all(req_head.as_bytes()).unwrap();
        client.flush().unwrap();
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(8));
            client.write_all(&chunk).unwrap();
            client.flush().unwrap();
        }
        let mut resp_bytes = Vec::new();
        client.read_to_end(&mut resp_bytes).unwrap();
        let resp_text = String::from_utf8_lossy(&resp_bytes);
        assert!(
            resp_text.starts_with("HTTP/1.1 200 OK"),
            "unexpected forward response: {resp_text}"
        );
        assert!(resp_text.ends_with("{\"ok\":true}"));

        forward_thread.join().unwrap();
        upstream_thread.join().unwrap();
    }

    #[test]
    fn responses_sse_rewrites_comment_keepalive_only_at_frame_boundary() {
        fn chunk(bytes: &[u8]) -> Vec<u8> {
            let mut v = format!("{:x}\r\n", bytes.len()).into_bytes();
            v.extend_from_slice(bytes);
            v.extend_from_slice(b"\r\n");
            v
        }

        let created = b"event: response.created\ndata: {\"type\":\"response.created\"}\n\n";
        let comment_ping = b": ping\n\n";
        // 多块拼接的普通 data 帧：第一块未以 \n\n 结束，第二块即便以 `: ping\n\n` 开头也绝不能误改写。
        let partial_data_part1 = b"event: response.output_text.delta\ndata: {\"delta\":\"hello";
        let partial_data_part2 = b": ping\"}\n\n";
        let after_boundary_ping = b": keepalive\r\n\r\n";

        let mut upstream = Vec::new();
        upstream.extend_from_slice(&chunk(created));
        upstream.extend_from_slice(&chunk(comment_ping));
        upstream.extend_from_slice(&chunk(partial_data_part1));
        upstream.extend_from_slice(&chunk(partial_data_part2));
        upstream.extend_from_slice(&chunk(after_boundary_ping));
        upstream.extend_from_slice(b"0\r\n\r\n");

        // 1) Responses SSE 开启改写：边界上的注释保活帧转为标准 keepalive 事件，分片 data 帧原样保留。
        let mut out_rewritten = Vec::new();
        stream_chunked_response(&mut Cursor::new(upstream.clone()), &mut out_rewritten, true).unwrap();
        let decoded_rewritten = read_chunked_body(&mut Cursor::new(out_rewritten), 1024 * 1024).unwrap();
        let mut expected = Vec::new();
        expected.extend_from_slice(created);
        expected.extend_from_slice(RESPONSES_SSE_KEEPALIVE_EVENT);
        expected.extend_from_slice(partial_data_part1);
        expected.extend_from_slice(partial_data_part2);
        expected.extend_from_slice(RESPONSES_SSE_KEEPALIVE_EVENT);
        assert_eq!(
            String::from_utf8(decoded_rewritten).unwrap(),
            String::from_utf8(expected).unwrap()
        );

        // 2) 非 Responses 路径（如 chat/completions）关闭改写：原样透传 `: ping\n\n`。
        let mut out_passthrough = Vec::new();
        stream_chunked_response(&mut Cursor::new(upstream), &mut out_passthrough, false).unwrap();
        let decoded_passthrough = read_chunked_body(&mut Cursor::new(out_passthrough), 1024 * 1024).unwrap();
        let mut expected_raw = Vec::new();
        expected_raw.extend_from_slice(created);
        expected_raw.extend_from_slice(comment_ping);
        expected_raw.extend_from_slice(partial_data_part1);
        expected_raw.extend_from_slice(partial_data_part2);
        expected_raw.extend_from_slice(after_boundary_ping);
        assert_eq!(decoded_passthrough, expected_raw);

        // 3) 路由与 Content-Type 判定。
        let sse_headers = vec![("Content-Type".to_string(), "text/event-stream; charset=utf-8".to_string())];
        let json_headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        assert!(is_responses_sse("/v1/responses", &sse_headers));
        assert!(is_responses_sse("/services/gemini-web2api/v1/responses", &sse_headers));
        assert!(!is_responses_sse("/v1/chat/completions", &sse_headers));
        assert!(!is_responses_sse("/v1/responses", &json_headers));
    }
}
