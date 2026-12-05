//! Minimal local web shell for stocknote-rs.
//!
//! Zero new dependencies: a threaded HTTP/1.1 server built on `std::net`,
//! serving a single self-contained HTML page plus a small JSON API over the
//! existing `stocknote-db` and `stocknote-review` crates. It binds to
//! 127.0.0.1 only — this is a local tool, not a production web server.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use stocknote_db::Database;

pub struct WebApp {
    db_path: PathBuf,
}

impl WebApp {
    pub fn new(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    fn db(&self) -> std::result::Result<Database, Box<dyn std::error::Error>> {
        let db = Database::open(&self.db_path)?;
        db.ensure_schema()?;
        Ok(db)
    }

    /// Handle one HTTP request. Returns (status, content_type, body).
    pub fn handle(&self, method: &str, path: &str, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        // Strip query string.
        let path = path.split('?').next().unwrap_or(path);
        match (method, path) {
            ("GET", "/") | ("GET", "/index.html") => (
                200,
                "text/html; charset=utf-8",
                INDEX_HTML.as_bytes().to_vec(),
            ),
            ("GET", "/api/stocks") => self.api_stocks(),
            ("GET", "/api/notes") => self.api_notes(),
            ("POST", "/api/review") => self.api_review(body),
            ("GET", "/api/health") => (
                200,
                "application/json; charset=utf-8",
                json!({"ok": true, "db": self.db_path.to_string_lossy()})
                    .to_string()
                    .into_bytes(),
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

    fn api_stocks(&self) -> (u16, &'static str, Vec<u8>) {
        let db = match self.db() {
            Ok(d) => d,
            Err(e) => return Self::err(e),
        };
        match db.list_stocks(false) {
            Ok(stocks) => {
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
            Err(e) => Self::err(e),
        }
    }

    fn api_notes(&self) -> (u16, &'static str, Vec<u8>) {
        let db = match self.db() {
            Ok(d) => d,
            Err(e) => return Self::err(e),
        };
        match db.list_notes(false) {
            Ok(notes) => {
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
            Err(e) => Self::err(e),
        }
    }

    fn api_review(&self, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        // Body is a CSV document. Run the golden-gated review engine on it.
        let csv = match std::str::from_utf8(body) {
            Ok(s) => s,
            Err(e) => return Self::err(e),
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

    /// Run the blocking HTTP server on 127.0.0.1:port.
    pub fn serve(self, port: u16) -> std::io::Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        let app = Arc::new(Mutex::new(self));
        eprintln!("stocknote-web listening on http://127.0.0.1:{port}");
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let app = Arc::clone(&app);
                    std::thread::spawn(move || {
                        if let Err(e) = handle_stream(stream, &app) {
                            eprintln!("connection error: {e}");
                        }
                    });
                }
                Err(e) => eprintln!("accept error: {e}"),
            }
        }
        Ok(())
    }
}

fn handle_stream(mut stream: TcpStream, app: &Arc<Mutex<WebApp>>) -> std::io::Result<()> {
    let mut buf = [0u8; 65536];
    let n = stream.read(&mut buf)?;
    if n == 0 {
        return Ok(());
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let mut lines = req.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut content_length = 0usize;
    for line in lines.by_ref() {
        if line.is_empty() {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = Vec::new();
    if content_length > 0 {
        let header_end = req.find("\r\n\r\n").map(|p| p + 4).unwrap_or(0);
        let already = n.saturating_sub(header_end);
        body.extend_from_slice(&buf[header_end..header_end + already.min(content_length)]);
        while body.len() < content_length {
            let m = stream.read(&mut buf)?;
            if m == 0 {
                break;
            }
            body.extend_from_slice(&buf[..m]);
        }
        body.truncate(content_length);
    }
    let (status, content_type, resp_body) = {
        let app = app.lock().unwrap();
        app.handle(&method, &path, &body)
    };
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        resp_body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(&resp_body)?;
    stream.flush()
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
async function j(url,opt){const r=await fetch(url,opt);return r.json()}
function bits(v){const a=[];if(v&1)a.push('nearBuy');if(v&2)a.push('nearSell');if(v&4)a.push('targetBuy');if(v&8)a.push('targetSell');return a.join(',')||'-'}
async function loadStocks(){const d=await j('/api/stocks');document.querySelector('#stocks tbody').innerHTML=d.stocks.map(s=>`<tr><td>${s.code}</td><td>${s.name}</td><td>${s.current_price??'-'}</td><td>${s.p_price_buy??'-'}</td><td>${bits(s.c_price_condition)}</td></tr>`).join('')}
async function loadNotes(){const d=await j('/api/notes');document.getElementById('notes').textContent=d.notes.map(n=>`#${n.id} ${n.title} (${n.created_at})`).join('\n')||'(空)'}
async function runReview(){const r=await fetch('/api/review',{method:'POST',body:document.getElementById('csv').value});const d=await r.json();document.getElementById('report').textContent=d.ok?`${d.count} 行\n\n${d.report}`:JSON.stringify(d)}
loadStocks();loadNotes();
</script></body></html>"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> WebApp {
        WebApp::new(std::env::temp_dir().join("stocknote-web-handler-test.db"))
    }

    #[test]
    fn serves_index_and_health() {
        let a = app();
        let (status, ct, body) = a.handle("GET", "/", b"");
        assert_eq!(status, 200);
        assert!(ct.starts_with("text/html"));
        assert!(String::from_utf8_lossy(&body).contains("StockNote Web"));

        let (status, ct, body) = a.handle("GET", "/api/health", b"");
        assert_eq!(status, 200);
        assert!(ct.starts_with("application/json"));
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["ok"], true);
    }

    #[test]
    fn unknown_path_is_404() {
        let (status, _, _) = app().handle("GET", "/nope", b"");
        assert_eq!(status, 404);
    }

    #[test]
    fn api_stocks_and_notes_return_json() {
        let a = app();
        let (status, _, body) = a.handle("GET", "/api/stocks", b"");
        assert_eq!(status, 200);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["ok"], true);
        assert!(v["stocks"].is_array());

        let (status, _, body) = a.handle("GET", "/api/notes", b"");
        assert_eq!(status, 200);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["ok"], true);
        assert!(v["notes"].is_array());
    }

    #[test]
    fn api_review_runs_golden_engine() {
        // analyze() requires >=61 daily bars; generate a deterministic series.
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
        let (status, _, body) = app().handle("POST", "/api/review", csv.as_bytes());
        assert_eq!(status, 200);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["ok"], true);
        assert!(v["report"].as_str().unwrap().contains("市场概览"));
    }
}
