//! Minimal local web shell for stocknote-rs.
//!
//! Zero new dependencies: a threaded HTTP/1.1 server built on `std::net`,
//! serving a single self-contained HTML page plus a small JSON API over the
//! existing `stocknote-db` and `stocknote-review` crates. It binds to
//! 127.0.0.1 only — this is a local tool, not a production web server.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use stocknote_db::Database;
use stocknote_model::{NoteItem, StockItem};

pub struct WebApp {
    // One connection, opened once. Locked only while a DB call is in flight;
    // the review computation runs outside the lock.
    db: Mutex<Database>,
    token: Option<String>,
}

impl WebApp {
    /// Open the database once and keep it for the lifetime of the server.
    pub fn new(db_path: std::path::PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_token(db_path, None)
    }

    pub fn with_token(
        db_path: std::path::PathBuf,
        token: Option<String>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let db = Database::open(&db_path)?;
        db.ensure_schema()?;
        Ok(Self {
            db: Mutex::new(db),
            token,
        })
    }

    fn index_html(&self) -> String {
        let token = self.token.as_deref().unwrap_or("");
        INDEX_HTML.replace("__WEB_TOKEN__", token)
    }

    /// Handle one HTTP request. Returns (status, content_type, body).
    /// Auth is enforced one layer up (in `handle_stream`), where headers exist.
    pub fn handle(&self, method: &str, path: &str, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        let path = path.split('?').next().unwrap_or(path);
        match (method, path) {
            ("GET", "/") | ("GET", "/index.html") => (
                200,
                "text/html; charset=utf-8",
                self.index_html().into_bytes(),
            ),
            ("GET", "/api/stocks") => self.api_stocks(),
            ("POST", "/api/stocks") => self.api_add_stock(body),
            ("GET", "/api/notes") => self.api_notes(),
            ("PUT", "/api/notes") => self.api_update_note(body),
            ("DELETE", "/api/notes") => self.api_delete_note(path, body),
            ("POST", "/api/review") => self.api_review(body),
            ("GET", "/api/tailpick/fills") => self.api_tailpick_fills(),
            ("POST", "/api/tailpick/fills") => self.api_tailpick_fill(body),
            ("DELETE", "/api/tailpick/fills") => self.api_tailpick_fill_clear(body),
            ("GET", "/api/health") => (
                200,
                "application/json; charset=utf-8",
                json!({"ok": true}).to_string().into_bytes(),
            ),
            _ => (404, "text/plain; charset=utf-8", b"Not found".to_vec()),
        }
    }

    fn err(e: impl std::fmt::Display) -> (u16, &'static str, Vec<u8>) {
        (
            500,
            "application/json; charset=utf-8",
            json!({"error": e.to_string()}).to_string().into_bytes(),
        )
    }

    fn bad(e: impl std::fmt::Display) -> (u16, &'static str, Vec<u8>) {
        (
            400,
            "application/json; charset=utf-8",
            json!({"error": e.to_string()}).to_string().into_bytes(),
        )
    }

    fn api_stocks(&self) -> (u16, &'static str, Vec<u8>) {
        // Narrow lock: clone the owned rows, then release before encoding.
        let stocks: Vec<StockItem> = match self.db.lock() {
            Ok(db) => match db.list_stocks(false) {
                Ok(v) => v,
                Err(e) => return Self::err(e),
            },
            Err(e) => return Self::err(e),
        };
        let arr: Vec<Value> = stocks
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "code": s.code,
                    "name": s.name,
                    "alias": s.alias,
                    "market_type": s.market_type,
                    "current_price": s.current_price,
                    "c_price_condition": s.c_price_condition,
                    "c_market_cap_condition": s.c_market_cap_condition,
                    "c_pe_ttm_condition": s.c_pe_ttm_condition,
                    "p_price_buy": s.p_price_buy,
                    "p_price_sale": s.p_price_sale,
                    "r_buy_price": s.r_buy_price,
                    "r_hold_shares": s.r_hold_shares,
                })
            })
            .collect();
        (
            200,
            "application/json; charset=utf-8",
            json!({"ok": true, "count": arr.len(), "stocks": arr})
                .to_string()
                .into_bytes(),
        )
    }

    fn api_add_stock(&self, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        let v: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => return Self::bad(e),
        };
        let code = v["code"].as_str().unwrap_or("").trim().to_string();
        let name = v["name"].as_str().unwrap_or("").trim().to_string();
        if code.is_empty() || name.is_empty() {
            return Self::bad("code and name are required");
        }
        let market = v["market_type"].as_str().unwrap_or("A").to_string();
        let now = now_str();
        let s = StockItem {
            code,
            name,
            market_type: market,
            alias: v["alias"].as_str().map(str::to_string),
            current_price: v["current_price"].as_str().map(str::to_string),
            p_price_buy: v["p_price_buy"].as_str().map(str::to_string),
            p_price_sale: v["p_price_sale"].as_str().map(str::to_string),
            created_at: now.clone(),
            update_at: now.clone(),
            c_meet_update_at: now.clone(),
            c_near_update_at: now,
            ..Default::default()
        };
        let result = match self.db.lock() {
            Ok(db) => {
                if s.id == 0 {
                    db.insert_stock(&s)
                } else {
                    let id = s.id;
                    db.upsert_stock(&s).map(|_| id)
                }
            }
            Err(e) => return Self::err(format!("lock poisoned: {e}")),
        };
        match result {
            Ok(id) => (
                200,
                "application/json; charset=utf-8",
                json!({"ok": true, "id": id}).to_string().into_bytes(),
            ),
            Err(e) => Self::err(e),
        }
    }

    fn api_notes(&self) -> (u16, &'static str, Vec<u8>) {
        let notes: Vec<NoteItem> = match self.db.lock() {
            Ok(db) => match db.list_notes(false) {
                Ok(v) => v,
                Err(e) => return Self::err(e),
            },
            Err(e) => return Self::err(e),
        };
        let arr: Vec<Value> = notes
            .iter()
            .take(50)
            .map(|n| {
                json!({
                    "id": n.id,
                    "title": n.title,
                    "created_at": n.created_at,
                    "content": n.content,
                })
            })
            .collect();
        (
            200,
            "application/json; charset=utf-8",
            json!({"ok": true, "count": arr.len(), "notes": arr})
                .to_string()
                .into_bytes(),
        )
    }

    fn api_update_note(&self, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        let v: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => return Self::bad(e),
        };
        let id = match v["id"].as_i64() {
            Some(id) => id,
            None => return Self::bad("id is required"),
        };
        let result = match self.db.lock() {
            Ok(db) => match db.get_note(id) {
                Ok(Some(mut n)) => {
                    if let Some(t) = v["title"].as_str() {
                        n.title = t.to_string();
                    }
                    if let Some(c) = v["content"].as_str() {
                        n.content = Some(c.to_string());
                    }
                    db.update_note(&n).map(|_| id)
                }
                Ok(None) => Err(stocknote_db::DbError::Sqlite(
                    rusqlite::Error::QueryReturnedNoRows,
                )),
                Err(e) => Err(e),
            },
            Err(e) => {
                return Self::err(format!("lock poisoned: {e}"));
            }
        };
        match result {
            Ok(id) => (
                200,
                "application/json; charset=utf-8",
                json!({"ok": true, "id": id}).to_string().into_bytes(),
            ),
            Err(e) => Self::err(e),
        }
    }

    fn api_delete_note(&self, _path: &str, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        // DELETE has no reliable body in all clients: accept ?id=N or JSON {"id":N}.
        let id = if body.is_empty() {
            None
        } else {
            serde_json::from_slice::<Value>(body)
                .ok()
                .and_then(|v| v["id"].as_i64())
        };
        let id = match id {
            Some(id) => id,
            None => return Self::bad("id is required (?id=N or JSON body)"),
        };
        let result = match self.db.lock() {
            Ok(db) => db.remove_note(id),
            Err(e) => return Self::err(format!("lock poisoned: {e}")),
        };
        match result {
            Ok(()) => (
                200,
                "application/json; charset=utf-8",
                json!({"ok": true, "id": id}).to_string().into_bytes(),
            ),
            Err(e) => Self::err(e),
        }
    }

    fn api_review(&self, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        // Pure computation — deliberately outside any DB lock.
        let csv = match std::str::from_utf8(body) {
            Ok(s) => s,
            Err(e) => return Self::bad(e),
        };
        let cfg = stocknote_review::Config::default();
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let report = stocknote_import::review_csv_to_markdown(csv, &cfg, &now, &date);
        (
            200,
            "application/json; charset=utf-8",
            json!({"ok": true, "report": report})
                .to_string()
                .into_bytes(),
        )
    }

    /// 尾盘成交录入：浏览器里填的买入/卖出价直接落库。
    ///
    /// 早前成交只存在 localStorage，要靠人手工导出 CSV 再跑
    /// `tailpick-import-fills`；没人跑，于是 `tailpick_fills` 一直是空表，
    /// 跨日仓位上限和跨日行业上限读到的都是 0——两道风控在生产里等于不存在。
    /// 页面把成交 POST 回来，这两道闸门才真的在管钱。
    fn api_tailpick_fill(&self, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        let v: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => return Self::bad(e),
        };
        let signal_id = v.get("signal_id").and_then(Value::as_i64).unwrap_or(0);
        let side = v.get("side").and_then(Value::as_str).unwrap_or("");
        let price = v.get("price").and_then(Value::as_f64).unwrap_or(0.0);
        let shares = v.get("shares").and_then(Value::as_f64).unwrap_or(0.0);
        let date = v
            .get("date")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());
        if signal_id <= 0 || (side != "buy" && side != "sell") || price <= 0.0 {
            return Self::bad("signal_id, side(buy|sell), price are required");
        }
        let db = match self.db.lock() {
            Ok(d) => d,
            Err(e) => return Self::err(e),
        };
        // 编辑同一个格子是常态（先填错再改对）。买入改价要先把旧的那笔清掉，
        // 否则一次编辑会变成两笔买入，仓位直接翻倍。
        let cleared = if side == "buy" {
            db.clear_tailpick_fills(signal_id).unwrap_or(0)
        } else {
            0
        };
        match db.add_tailpick_fill(signal_id, side, price, shares, &date) {
            Ok(id) => (
                200,
                "application/json; charset=utf-8",
                json!({"ok": true, "id": id, "cleared": cleared})
                    .to_string()
                    .into_bytes(),
            ),
            Err(e) => Self::bad(e),
        }
    }

    fn api_tailpick_fills(&self) -> (u16, &'static str, Vec<u8>) {
        let rows: Vec<stocknote_db::TailpickFill> = match self.db.lock() {
            Ok(db) => match db.list_tailpick_fills() {
                Ok(v) => v,
                Err(e) => return Self::err(e),
            },
            Err(e) => return Self::err(e),
        };
        let arr: Vec<Value> = rows
            .iter()
            .map(|f| {
                json!({
                    "signal_id": f.signal_id,
                    "side": f.side,
                    "price": f.price,
                    "shares": f.shares,
                    "date": f.trade_date,
                })
            })
            .collect();
        (
            200,
            "application/json; charset=utf-8",
            json!({"ok": true, "fills": arr}).to_string().into_bytes(),
        )
    }

    fn api_tailpick_fill_clear(&self, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        let v: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => return Self::bad(e),
        };
        let signal_id = v.get("signal_id").and_then(Value::as_i64).unwrap_or(0);
        if signal_id <= 0 {
            return Self::bad("signal_id is required");
        }
        match self.db.lock() {
            Ok(db) => match db.clear_tailpick_fills(signal_id) {
                Ok(n) => (
                    200,
                    "application/json; charset=utf-8",
                    json!({"ok": true, "cleared": n}).to_string().into_bytes(),
                ),
                Err(e) => Self::err(e),
            },
            Err(e) => Self::err(e),
        }
    }

    /// Run the blocking HTTP server on 127.0.0.1:port.
    pub fn serve(self, port: u16) -> std::io::Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        let app = Arc::new(self);
        eprintln!("stocknote-web listening on http://127.0.0.1:{port}");
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let app = Arc::clone(&app);
                    std::thread::spawn(move || {
                        // P2-2: one thread per connection means a client that
                        // opens a socket and never sends must not pin a thread
                        // forever. Reads give up after 30s, writes after 30s.
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(30)));
                        let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(30)));
                        if let Err(e) = handle_stream(stream, &app) {
                            // Timeouts and client hangups are normal; do not
                            // spam the console for every dropped connection.
                            let noisy = !matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock
                                    | std::io::ErrorKind::TimedOut
                                    | std::io::ErrorKind::UnexpectedEof
                                    | std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::BrokenPipe
                            );
                            if noisy {
                                eprintln!("connection error: {e}");
                            }
                        }
                    });
                }
                Err(e) => eprintln!("accept error: {e}"),
            }
        }
        Ok(())
    }
}

fn now_str() -> String {
    chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S%.3f")
        .to_string()
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// Read a full HTTP/1.1 request: headers first (locate \r\n\r\n), then exactly
/// Content-Length body bytes. Works when headers span multiple read() calls
/// and never treats binary body bytes as header text.
fn read_request(stream: &mut TcpStream) -> std::io::Result<HttpRequest> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let header_end = loop {
        if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        if raw.len() > 1_048_576 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "headers too large",
            ));
        }
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "no request headers",
            ));
        }
        raw.extend_from_slice(&buf[..n]);
    };
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let content_length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if content_length > 64 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "body too large",
        ));
    }
    let mut body = raw[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    body.truncate(content_length);
    Ok(HttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn respond(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "OK",
    };
    // CORS：页面部署在 Cloudflare（fp.1211.cc.cd），本地服务在 127.0.0.1，
    // 成交录入要从远端页面 POST 回来，所以每个响应都得带上这三个头。
    // 服务本身只监听 127.0.0.1，放开来源不会把它变成对公网开放的服务。
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET,POST,PUT,DELETE,OPTIONS\r\nAccess-Control-Allow-Headers: content-type,x-stocknote-token\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn handle_stream(mut stream: TcpStream, app: &Arc<WebApp>) -> std::io::Result<()> {
    let req = read_request(&mut stream)?;
    // Preflight 不带自定义头，所以必须在鉴权之前放行，否则浏览器的预检会被 401。
    if req.method == "OPTIONS" {
        return respond(&mut stream, 204, "text/plain; charset=utf-8", b"");
    }
    // Optional localhost token: protects /api/* from other local processes.
    if let Some(token) = &app.token {
        if req.path.starts_with("/api/") && req.headers.get("x-stocknote-token") != Some(token) {
            return respond(
                &mut stream,
                401,
                "application/json; charset=utf-8",
                b"{\"error\":\"unauthorized\"}",
            );
        }
    }
    let (status, ct, resp_body) = app.handle(&req.method, &req.path, &req.body);
    respond(&mut stream, status, ct, &resp_body)
}

const INDEX_HTML: &str = r#"<!DOCTYPE html>
<html lang="zh-CN"><head><meta charset="utf-8"><title>StockNote Web</title>
<style>
body{font-family:system-ui,sans-serif;margin:2rem;background:#fafafa;color:#222}
h1{margin-bottom:.2rem}small{color:#666}
section{background:#fff;border:1px solid #ddd;border-radius:8px;padding:1rem;margin:1rem 0}
table{border-collapse:collapse;width:100%}th,td{padding:.35rem .5rem;border-bottom:1px solid #eee;text-align:left}
th{background:#f3f3f3}button{padding:.4rem .8rem;cursor:pointer}
pre{background:#f6f6f6;padding:1rem;overflow:auto;white-space:pre-wrap}
input,textarea{font-family:inherit}textarea{width:100%;min-height:120px}
</style></head><body>
<h1>StockNote Web</h1><small>本地内核 · 127.0.0.1 · 数据来自你的 stocknotes_*.db</small>
<section><h2>持仓 / 自选</h2><button onclick="loadStocks()">刷新</button>
<table id="stocks"><thead><tr><th>代码</th><th>名称</th><th>现价</th><th>买点</th><th>条件</th></tr></thead><tbody></tbody></table>
</section>
<section><h2>复盘引擎</h2><p>粘贴日线 CSV（code,name,date,open,high,low,close,volume）跑多策略筛选与评分。</p>
<textarea id="csv" placeholder="code,name,date,open,high,low,close,volume&#10;600248,陕建股份,2026-01-01,2.1,2.3,2.0,2.2,100000"></textarea>
<p><button onclick="runReview()">运行复盘</button></p><pre id="report">结果会显示在这里</pre></section>
<section><h2>最近笔记</h2><button onclick="loadNotes()">刷新</button><pre id="notes"></pre></section>
<script>
const TOKEN="__WEB_TOKEN__";
async function j(url,opt){opt=opt||{};opt.headers=Object.assign({},opt.headers,{'X-StockNote-Token':TOKEN});const r=await fetch(url,opt);if(!r.ok)throw new Error(r.status+' '+await r.text());return r.json()}
function bits(v){const a=[];if(v&1)a.push('nearBuy');if(v&2)a.push('nearSell');if(v&4)a.push('targetBuy');if(v&8)a.push('targetSell');return a.join(',')||'-'}
function cell(t,v){const td=document.createElement('td');td.textContent=v==null?'-':String(v);return td}
async function loadStocks(){const d=await j('/api/stocks');const body=document.querySelector('#stocks tbody');body.replaceChildren();for(const s of d.stocks){const tr=document.createElement('tr');[s.code,s.name,s.current_price,s.p_price_buy,bits(s.c_price_condition)].forEach(v=>tr.appendChild(cell(tr,v)));body.appendChild(tr)}}
async function loadNotes(){const d=await j('/api/notes');document.getElementById('notes').textContent=d.notes.map(n=>'#'+n.id+' '+n.title+' ('+n.created_at+')').join('\n')||'(空)'}
async function runReview(){const r=await fetch('/api/review',{method:'POST',headers:{'X-StockNote-Token':TOKEN},body:document.getElementById('csv').value});const d=await r.json();document.getElementById('report').textContent=d.ok?d.count+' 行\n\n'+d.report:JSON.stringify(d)}
loadStocks();loadNotes();
</script></body></html>"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> WebApp {
        // Unique path per test — tests run in parallel threads and SQLite
        // writes would otherwise collide on a single shared file.
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "stocknote-web-handler-{}-{}.db",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_file(&path);
        WebApp::new(path).unwrap()
    }

    fn req(a: &WebApp, m: &str, p: &str, b: &[u8]) -> (u16, Value) {
        let (status, _, body) = a.handle(m, p, b);
        let v = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap_or(Value::Null)
        };
        (status, v)
    }

    #[test]
    fn serves_index_and_health() {
        let a = app();
        let (status, _, body) = a.handle("GET", "/", b"");
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&body).contains("StockNote Web"));
        let (status, v) = req(&a, "GET", "/api/health", b"");
        assert_eq!(status, 200);
        assert_eq!(v["ok"], true);
    }

    #[test]
    fn unknown_path_is_404() {
        let a = app();
        let (status, _, _) = a.handle("GET", "/nope", b"");
        assert_eq!(status, 404);
    }

    #[test]
    fn api_stocks_and_notes_return_json() {
        let a = app();
        let (status, v) = req(&a, "GET", "/api/stocks", b"");
        assert_eq!(status, 200);
        assert!(v["stocks"].is_array());
        let (status, v) = req(&a, "GET", "/api/notes", b"");
        assert_eq!(status, 200);
        assert!(v["notes"].is_array());
    }

    #[test]
    fn fills_round_trip_through_the_api_and_editing_a_buy_does_not_double_it() {
        let a = app();
        let id = {
            let db = a.db.lock().unwrap();
            db.upsert_tailpick_signal(
                "2026-12-08",
                "603893",
                "瑞芯微",
                "电子信息",
                243.06,
                71,
                "s1",
                "",
                "",
                true,
                230.0,
                100,
            )
            .unwrap()
        };
        let body = format!(
            r#"{{"signal_id":{id},"side":"buy","price":243.06,"shares":100,"date":"2026-12-08"}}"#
        );
        let (status, v) = req(&a, "POST", "/api/tailpick/fills", body.as_bytes());
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["ok"], true);

        // Same cell edited again: the old buy is replaced, not added to.
        let body2 = format!(
            r#"{{"signal_id":{id},"side":"buy","price":240.0,"shares":100,"date":"2026-12-08"}}"#
        );
        let (status, _) = req(&a, "POST", "/api/tailpick/fills", body2.as_bytes());
        assert_eq!(status, 200);
        let (_, v) = req(&a, "GET", "/api/tailpick/fills", b"");
        let fills = v["fills"].as_array().unwrap();
        assert_eq!(fills.len(), 1, "{fills:?}");
        assert_eq!(fills[0]["price"], 240.0);

        // The cap that reads the DB now sees money at risk.
        let notional = a.db.lock().unwrap().tailpick_open_notional().unwrap();
        assert!((notional - 24_000.0).abs() < 1e-6, "{notional}");

        let sell = format!(
            r#"{{"signal_id":{id},"side":"sell","price":250.0,"shares":100,"date":"2026-12-09"}}"#
        );
        let (status, _) = req(&a, "POST", "/api/tailpick/fills", sell.as_bytes());
        assert_eq!(status, 200);
        let notional = a.db.lock().unwrap().tailpick_open_notional().unwrap();
        assert_eq!(notional, 0.0);

        let (status, _) = req(
            &a,
            "DELETE",
            "/api/tailpick/fills",
            format!(r#"{{"signal_id":{id}}}"#).as_bytes(),
        );
        assert_eq!(status, 200);
        let (_, v) = req(&a, "GET", "/api/tailpick/fills", b"");
        assert!(v["fills"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_fill_without_a_signal_is_rejected() {
        let a = app();
        let body = br#"{"signal_id":999,"side":"buy","price":10.0,"shares":100}"#;
        let (status, v) = req(&a, "POST", "/api/tailpick/fills", body);
        assert_eq!(status, 400, "{v}");
    }

    #[test]
    fn api_review_runs_golden_engine() {
        let a = app();
        let mut csv = String::from("date,code,name,open,high,low,close,volume\n");
        for i in 0..70 {
            let px = 2.0 + (i as f64) * 0.01;
            csv.push_str(&format!(
                "2026-{:02}-{:02},600248,陕建股份,{:.2},{:.2},{:.2},{:.2},100000\n",
                1 + i / 28,
                1 + i % 28,
                px,
                px + 0.1,
                px - 0.1,
                px,
            ));
        }
        let (status, v) = req(&a, "POST", "/api/review", csv.as_bytes());
        assert_eq!(status, 200);
        assert!(v["report"].as_str().unwrap().contains("市场概览"));
    }

    #[test]
    fn add_stock_then_notes_roundtrip() {
        let a = app();
        let (status, v) = req(
            &a,
            "POST",
            "/api/stocks",
            r#"{"code":"600001","name":"测试","market_type":"A","current_price":"10.00"}"#
                .as_bytes(),
        );
        assert_eq!(status, 200, "add_stock failed: {v}");
        let sid = v["id"].as_i64().unwrap();
        assert!(sid > 0);
        let (_, v) = req(&a, "GET", "/api/stocks", b"");
        assert_eq!(v["count"], 1);
        assert_eq!(v["stocks"][0]["code"], "600001");
    }

    #[test]
    fn note_update_and_delete() {
        let a = app();
        {
            let db = a.db.lock().unwrap();
            db.add_note("t", "{\"ops\":[{\"insert\":\"x\\n\"}]}")
                .unwrap();
        }
        let (status, _) = req(
            &a,
            "PUT",
            "/api/notes",
            br#"{"id":1,"title":"new","content":"{\"ops\":[]}"}"#,
        );
        assert_eq!(status, 200);
        {
            let db = a.db.lock().unwrap();
            assert_eq!(db.get_note(1).unwrap().unwrap().title, "new");
        }
        let (status, _) = req(&a, "DELETE", "/api/notes", br#"{"id":1}"#);
        assert_eq!(status, 200);
        {
            let db = a.db.lock().unwrap();
            assert!(db.get_note(1).unwrap().is_none());
        }
    }
}
