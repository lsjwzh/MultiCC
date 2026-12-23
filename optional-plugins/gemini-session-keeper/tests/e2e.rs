//! 端到端（对应 Node 版 keeper.test.mjs）：常驻进程 → 无头 Chrome → 读 cookie → 推给假的 Web2API。
//!
//! 测试自己另开一条调试端口连接往浏览器里塞伪造的 cookie（插件本身只走管道，不开端口）。
//! 本机没有 Google Chrome 时跳过。也验证常驻协议：hello、run 转发、stdin 结束后关浏览器退出。

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CHROME: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const TOKEN: &str = "test-token-123";

#[derive(Clone, Debug)]
struct Push {
    auth: String,
    body: Value,
}

/// 假的 Web2API：只认 POST /admin/api/cookies/sync，记下每次收到的请求。
fn fake_web2api() -> (u16, Arc<Mutex<Vec<Push>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let pushes = Arc::new(Mutex::new(Vec::new()));
    let store = pushes.clone();
    std::thread::spawn(move || {
        let mut last_key: Option<String> = None;
        for stream in listener.incoming().flatten() {
            let Some((line, headers, body)) = read_request(&stream) else { continue };
            let auth = headers.get("authorization").cloned().unwrap_or_default();
            let (code, reply) = if !line.starts_with("POST /admin/api/cookies/sync ") {
                (404, json!({ "error": "nope" }))
            } else {
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                store.lock().unwrap().push(Push { auth: auth.clone(), body: body.clone() });
                if auth != format!("Bearer {TOKEN}") {
                    (401, json!({ "success": false, "error": "token 不对" }))
                } else {
                    let key = body["cookie"].to_string();
                    let action = match &last_key {
                        None => "added",
                        Some(k) if *k == key => "unchanged",
                        _ => "updated",
                    };
                    last_key = Some(key);
                    (200, json!({ "success": true, "id": 7, "action": action, "message": format!("账号 #7 {action}") }))
                }
            };
            let text = reply.to_string();
            let mut s = &stream;
            let _ = write!(
                s,
                "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (port, pushes)
}

fn read_request(stream: &TcpStream) -> Option<(String, std::collections::HashMap<String, String>, Vec<u8>)> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut headers = std::collections::HashMap::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some((line, headers, body))
}

/// 假的会话页：随便回一个 HTML。
fn fake_site() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = read_request(&stream);
            let page = "<!doctype html><title>fake</title><p>ok</p>";
            let mut s = &stream;
            let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}", page.len());
        }
    });
    port
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// 测试自己的调试端口连接，只用来塞 / 删 cookie。
struct TestCdp {
    ws: tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>,
    next: u64,
}

impl TestCdp {
    fn connect(port: u16) -> TestCdp {
        let deadline = Instant::now() + Duration::from_secs(20);
        let url = loop {
            if let Some(url) = ws_url(port) {
                break url;
            }
            assert!(Instant::now() < deadline, "调试端口 20 秒没就绪");
            std::thread::sleep(Duration::from_millis(200));
        };
        let (ws, _) = tungstenite::connect(url).expect("连不上调试端口");
        TestCdp { ws, next: 0 }
    }

    fn send(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.ws.send(tungstenite::Message::text(json!({ "id": id, "method": method, "params": params }).to_string())).unwrap();
        loop {
            let msg = self.ws.read().unwrap();
            let Ok(text) = msg.to_text() else { continue };
            let Ok(v) = serde_json::from_str::<Value>(text) else { continue };
            if v["id"] == id {
                return v;
            }
        }
    }

    fn set(&mut self, cookies: Value) {
        let r = self.send("Storage.setCookies", json!({ "cookies": cookies }));
        assert!(r.get("error").is_none(), "setCookies 失败：{r}");
    }
}

fn ws_url(port: u16) -> Option<String> {
    // Chrome 的调试端口不理 connection: close，响应完也不关连接：按 Content-Length 读。
    let s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut w = &s;
    write!(w, "GET /json/version HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\n\r\n").ok()?;
    let mut reader = BufReader::new(&s);
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().ok()?;
            }
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice::<Value>(&body).ok()?["webSocketDebuggerUrl"].as_str().map(str::to_string)
}

struct Plugin {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    stderr: Arc<Mutex<String>>,
}

impl Plugin {
    fn start(data_dir: &Path) -> Plugin {
        let mut child = Command::new(env!("CARGO_BIN_EXE_gemini-session-keeper"))
            .arg("serve")
            .env("MULTICC_PLUGIN_DATA_DIR", data_dir)
            .env("MULTICC_PLUGIN_ID", "gemini-session-keeper")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let sink = stderr.clone();
        let mut err = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
        let stdin = child.stdin.take();
        Plugin { child, stdin, lines: rx, stderr }
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn reply(&self, id: i64) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).expect("10 秒内没有回应");
            if line["id"] == id {
                return line;
            }
        }
    }

    fn run(&mut self, id: i64, command: &str, input: Value) -> Value {
        self.send(json!({ "id": id, "type": "run", "command": command, "input": input }));
        self.reply(id)
    }
}

fn wait_for(what: &str, ms: u64, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while !f() {
        assert!(Instant::now() < deadline, "等了 {ms}ms 也没等到：{what}");
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn names(body: &Value) -> Vec<String> {
    body["cookie"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_string()).collect()
}

fn read_status(dir: &Path) -> Value {
    std::fs::read(dir.join("status.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gsk-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn resident_keeper_syncs_cookies_end_to_end() {
    if !Path::new(CHROME).exists() {
        eprintln!("skip: 本机没有 Google Chrome");
        return;
    }
    let dir = temp_dir();
    let (api_port, pushes) = fake_web2api();
    let site_port = fake_site();
    let cdp_port = free_port();
    std::fs::write(dir.join(".env"), format!("API_KEY=sk-test\nADMIN_TOKEN=\"{TOKEN}\"\n")).unwrap();
    let config = json!({
        "profileDir": dir.join("profile"),
        "envFile": dir.join(".env"),
        "server": format!("http://127.0.0.1:{api_port}"),
        "targetUrl": format!("http://127.0.0.1:{site_port}/app"),
        "cookieHost": "gemini.google.com",
        "headless": true,
        "minimize": false,
        "chromeArgs": [format!("--remote-debugging-port={cdp_port}"), "--use-mock-keychain"],
        "pollSecs": 5, "minPushSecs": 5, "heartbeatSecs": 600, "staleSecs": 600, "failurePauseSecs": 0,
    });
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();

    let mut plugin = Plugin::start(&dir);
    let hello = plugin.lines.recv_timeout(Duration::from_secs(20)).expect("没收到 hello");
    assert_eq!(hello["event"], "hello");
    assert_eq!(hello["protocol"], 1);

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // 没登录：保活器起来了，但一次都不推。
        wait_for("保活器连上 Chrome", 30_000, || read_status(&dir)["chrome_version"].as_str().is_some_and(|v| !v.is_empty()));
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(pushes.lock().unwrap().len(), 0, "没登录不该推送");
        let status = plugin.run(1, "status", json!({}));
        assert_eq!(status["ok"], true);
        assert_eq!(status["data"]["resident"], true);
        assert_eq!(status["data"]["status"]["logged_in"], false);

        // 登录（伪造 cookie，外加几个不该被推的干扰项）。
        let mut cdp = TestCdp::connect(cdp_port);
        let g = |name: &str, value: &str| json!({ "name": name, "value": value, "domain": ".google.com", "path": "/", "secure": true });
        cdp.set(json!([
            g("SID", "sid-1"), g("HSID", "hsid-1"), g("SAPISID", "sapisid-1"), g("__Secure-1PSID", "psid-1"),
            g("__Secure-1PSIDTS", "ts-1"), g("OSID", "osid-1"), g("NID", "nid-1"),
            { "name": "YSC", "value": "ysc", "domain": ".youtube.com", "path": "/", "secure": true },
            { "name": "HOSTONLY", "value": "h", "domain": "google.com", "path": "/" },
        ]));

        // 面板的「立即同步」不用等下一轮。
        assert_eq!(plugin.run(2, "sync-now", json!({}))["ok"], true);
        wait_for("首次推送", 15_000, || !pushes.lock().unwrap().is_empty());
        let first = pushes.lock().unwrap()[0].clone();
        assert_eq!(first.auth, format!("Bearer {TOKEN}"), "管理 token 要从 .env 读出来放进 Authorization");
        assert_eq!(first.body["label"], "gemini-keeper");
        assert_eq!(first.body["authuser"], 0);
        assert_eq!(names(&first.body), ["HSID", "NID", "OSID", "SAPISID", "SID", "__Secure-1PSID", "__Secure-1PSIDTS"]);
        let mut keys: Vec<String> = first.body["cookie"][0].as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["domain", "name", "path", "value"], "每条 cookie 只带这四个字段");

        // 没变化就不重复推。
        std::thread::sleep(Duration::from_secs(6));
        assert_eq!(pushes.lock().unwrap().len(), 1, "cookie 没变不该重复推");

        // 票据轮转：下一轮就推新值。
        cdp.set(json!([g("__Secure-1PSIDTS", "ts-2")]));
        wait_for("轮转后的推送", 15_000, || pushes.lock().unwrap().len() >= 2);
        let second = pushes.lock().unwrap()[1].clone();
        let ticket = second.body["cookie"].as_array().unwrap().iter().find(|c| c["name"] == "__Secure-1PSIDTS").unwrap().clone();
        assert_eq!(ticket["value"], "ts-2");
        wait_for("状态记下 changed", 5_000, || read_status(&dir)["last_push"]["reason"] == "changed");
        assert!(read_status(&dir)["psidts_changed_at"].as_str().unwrap_or("").starts_with("20"));

        // 没被盯的 cookie 变了不触发推送。
        cdp.set(json!([g("NID", "nid-2")]));
        std::thread::sleep(Duration::from_secs(6));
        assert_eq!(pushes.lock().unwrap().len(), 2, "NID 变了不该推送");

        // 登出：SAPISID 置空就停推（Chrome 里空值等同删除；挑 cookie 时也会过滤空值）。
        cdp.set(json!([g("SAPISID", "")]));
        wait_for("状态变成未登录", 15_000, || read_status(&dir)["logged_in"] == false);
        std::thread::sleep(Duration::from_secs(6));
        assert_eq!(pushes.lock().unwrap().len(), 2, "登出后不该再推");

        // 面板命令：日志能读到、设置能改；输出里都不能有 token 或 cookie 值。
        let logs = plugin.run(3, "logs", json!({ "lines": 50 }));
        assert!(logs["data"]["lines"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("已同步到 Web2API")));
        let raw_status = std::fs::read_to_string(dir.join("status.json")).unwrap();
        let raw_log = std::fs::read_to_string(dir.join("keeper.log")).unwrap();
        let stderr = plugin.stderr.lock().unwrap().clone();
        for secret in [TOKEN, "ts-2", "sapisid-1", "psid-1"] {
            assert!(!raw_status.contains(secret), "status.json 里不该有 {secret}");
            assert!(!raw_log.contains(secret), "keeper.log 里不该有 {secret}");
            assert!(!stderr.contains(secret), "标准错误里不该有 {secret}");
            assert!(!status.to_string().contains(secret), "status 命令里不该有 {secret}");
        }
    }));

    // stdin 结束：插件关掉浏览器再退出。
    drop(plugin.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(15);
    let code = loop {
        if let Some(status) = plugin.child.try_wait().unwrap() {
            break status.code();
        }
        if Instant::now() > deadline {
            let _ = plugin.child.kill();
            panic!("stdin 关掉 15 秒后插件还没退出");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let chrome_left = TcpStream::connect(("127.0.0.1", cdp_port)).is_ok();
    let tail: String = plugin.stderr.lock().unwrap().lines().rev().take(14).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = outcome {
        eprintln!("--- 插件输出（最后 14 行）---\n{tail}");
        std::panic::resume_unwind(e);
    }
    assert_eq!(code, Some(0), "stdin 结束应正常退出");
    assert!(!chrome_left, "插件退出后保活浏览器应该已经关掉");
}
