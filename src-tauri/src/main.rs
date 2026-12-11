#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

// ── P5: 타임아웃 상수 ────────────────────────────────────────────
/// 요청 헤더(첫 응답)까지 기다리는 최대 시간.
const HEADER_TIMEOUT: Duration = Duration::from_secs(120);
/// 스트림에서 다음 청크까지 허용하는 유휴 시간. 이 시간 동안 데이터가 없으면 중단.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// 연결 테스트(/models) 타임아웃.
const TEST_TIMEOUT: Duration = Duration::from_secs(25);
/// 총 시도 횟수 (1회 + 재시도 2회).
const MAX_ATTEMPTS: u32 = 3;
const TOOL_OUTPUT_CAP: usize = 8000;
const TOOL_PREVIEW: usize = 1000;
const MAX_STEPS: usize = 30;

// ── P8: 컨텍스트 트리밍 상수 ────────────────────────────────────
/// 프롬프트에 실어보낼 대화의 최대 문자 수(대략적 토큰 예산).
const MAX_CONTEXT_CHARS: usize = 120_000;
/// 최근 몇 개 메시지는 무조건 보존한다.
const KEEP_RECENT_MSGS: usize = 24;

// ── P7: 경로 ────────────────────────────────────────────────────
fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// 사용자 데이터 디렉터리: %APPDATA%\TabMindRust
/// 실패하면 exe 옆 디렉터리로 폴백한다(포터블 실행 대응).
fn data_dir() -> PathBuf {
    if let Some(base) = std::env::var_os("APPDATA") {
        let dir = PathBuf::from(base).join("TabMindRust");
        if fs::create_dir_all(&dir).is_ok() {
            return dir;
        }
    }
    let fallback = app_dir();
    let _ = fs::create_dir_all(&fallback);
    fallback
}

/// 예전 버전이 쓰던 위치들 (마이그레이션 소스).
fn legacy_dirs() -> Vec<PathBuf> {
    let mut v = vec![app_dir()];
    if let Ok(cwd) = std::env::current_dir() {
        if !v.contains(&cwd) {
            v.push(cwd);
        }
    }
    v
}

/// 새 위치에 파일이 없고 예전 위치에 있으면 복사한다. (원본은 지우지 않음)
fn migrate_file(target: &PathBuf) {
    if target.exists() {
        return;
    }
    let name = match target.file_name() {
        Some(n) => n.to_owned(),
        None => return,
    };
    for dir in legacy_dirs() {
        let old = dir.join(&name);
        if old.exists() && old != *target {
            if let Some(parent) = target.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::copy(&old, target);
            return;
        }
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n).collect();
        out.push('…');
        out
    }
}

// ── P8: 컨텍스트 트리밍 ─────────────────────────────────────────
fn msg_len(m: &Value) -> usize {
    m.get("content")
        .and_then(|c| c.as_str())
        .map(|s| s.chars().count())
        .unwrap_or(0)
}

/// tool 호출/응답 짝이 깨지면 API가 400을 낸다.
/// 짝을 이루는 메시지는 절대 자르지 않는다.
fn is_removable(m: &Value) -> bool {
    let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("");
    if role == "tool" || role == "system" {
        return false;
    }
    if m.get("tool_calls").is_some() {
        return false;
    }
    role == "user" || role == "assistant"
}

/// 대화가 문자 예산을 넘으면 오래된 메시지부터 버린다.
/// 시스템 프롬프트와 최근 KEEP_RECENT_MSGS 개는 항상 보존한다.
/// 오래된 tool 응답 본문만 먼저 축약해 대화 문맥을 최대한 보존한다(tool-result-pruner).
fn prune_old_tool_results(conversation: &mut [Value]) {
    let keep_from = conversation.len().saturating_sub(KEEP_RECENT_MSGS);
    for msg in conversation.iter_mut().take(keep_from) {
        if msg.get("role").and_then(|r| r.as_str()) != Some("tool") {
            continue;
        }
        let Some(content) = msg.get("content").and_then(|c| c.as_str()) else {
            continue;
        };
        if content.chars().count() > 600 {
            let head: String = content.chars().take(350).collect();
            msg["content"] = json!(format!("{}\n... [이전 도구 출력 축약됨]", head));
        }
    }
}

fn trim_context(conversation: &mut Vec<Value>) -> usize {
    let mut total: usize = conversation.iter().map(msg_len).sum();
    if total <= MAX_CONTEXT_CHARS {
        return 0;
    }
    // 1단계: 오래된 tool 결과 본문부터 축약(tool-result-pruner)
    prune_old_tool_results(conversation);
    total = conversation.iter().map(msg_len).sum();
    if total <= MAX_CONTEXT_CHARS {
        return 0;
    }
    let has_system = conversation
        .first()
        .map(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
        .unwrap_or(false);
    let head = if has_system { 1 } else { 0 };
    let mut dropped = 0usize;

    while total > MAX_CONTEXT_CHARS {
        let keep_from = conversation.len().saturating_sub(KEEP_RECENT_MSGS);
        if keep_from <= head {
            break;
        }
        let Some(idx) = (head..keep_from).find(|&i| is_removable(&conversation[i])) else {
            break;
        };
        let removed = conversation.remove(idx);
        total = total.saturating_sub(msg_len(&removed));
        dropped += 1;
    }

    // 최근 메시지만 남았는데도 예산을 넘으면(거대한 tool 결과 등),
    // 마지막 메시지(= 현재 사용자 발화)만 보호하고 긴 것부터 내용을 줄인다.
    shrink_oversized(conversation);
    dropped
}

/// 예산 초과분을 메시지 내용 절단으로 흡수한다.
/// 마지막 메시지는 절대 건드리지 않는다.
fn shrink_oversized(conversation: &mut Vec<Value>) {
    let mut total: usize = conversation.iter().map(msg_len).sum();
    if total <= MAX_CONTEXT_CHARS {
        return;
    }
    let protect_last = conversation.len().saturating_sub(1);

    while total > MAX_CONTEXT_CHARS {
        let mut best: Option<(usize, usize)> = None;
        for i in 0..protect_last {
            let l = msg_len(&conversation[i]);
            if l > 1 && best.map(|(_, bl)| l > bl).unwrap_or(true) {
                best = Some((i, l));
            }
        }
        let Some((idx, len)) = best else { break };
        let keep = (len / 2).max(1);
        let s = conversation[idx]
            .get("content")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        let cut: String = s.chars().take(keep).collect();
        conversation[idx]["content"] = json!(format!("{}…[truncated]", cut));
        let newlen = msg_len(&conversation[idx]);
        total = total.saturating_sub(len.saturating_sub(newlen));
    }
}

// ── P10: 취소 레지스트리 ────────────────────────────────────────
static CANCEL: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn cancel_set() -> &'static Mutex<HashSet<String>> {
    CANCEL.get_or_init(|| Mutex::new(HashSet::new()))
}

fn is_cancelled(tab_id: &str) -> bool {
    cancel_set().lock().map(|s| s.contains(tab_id)).unwrap_or(false)
}

fn clear_cancel(tab_id: &str) {
    if let Ok(mut s) = cancel_set().lock() {
        s.remove(tab_id);
    }
}

#[tauri::command]
async fn agent_cancel(tab_id: String) -> Result<Value, String> {
    cancel_set()
        .lock()
        .map_err(|e| e.to_string())?
        .insert(tab_id.clone());
    Ok(json!({ "ok": true, "tabId": tab_id }))
}

// ── HTTP 클라이언트 ──────────────────────────────────────────────
/// 전체 요청에 걸리는 `.timeout()` 은 스트리밍 본문 읽기도 함께 죽이므로 쓰지 않는다.
/// 연결 단계만 제한하고, 응답 대기/유휴는 tokio::time::timeout 으로 개별 제어한다.
fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

// ── 설정 / 상태 ─────────────────────────────────────────────────
#[tauri::command]
async fn config_load() -> Result<Value, String> {
    let target = data_dir().join("config.json");
    migrate_file(&target);

    let candidates = [
        target,
        app_dir().join("config.json"),
        PathBuf::from("config.json"),
    ];
    for path in candidates {
        if path.exists() {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(val) = serde_json::from_str::<Value>(&content) {
                    return Ok(val);
                }
            }
        }
    }
    if let Ok(val) = serde_json::from_str::<Value>(include_str!("../../config.json")) {
        return Ok(val);
    }
    Ok(json!({}))
}

#[tauri::command]
async fn state_load() -> Result<Value, String> {
    let path = data_dir().join("tabmind-state.json");
    migrate_file(&path);
    if path.exists() {
        let content = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let val = serde_json::from_str::<Value>(&content).map_err(|e| e.to_string())?;
        return Ok(val);
    }
    Ok(Value::Null)
}

#[tauri::command]
async fn state_save(state: Value) -> Result<Value, String> {
    let dir = data_dir();
    let path = dir.join("tabmind-state.json");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let pretty = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
    fs::write(&path, pretty).map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true, "path": path.to_string_lossy() }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestEndpointPayload {
    base_url: String,
    api_key: Option<String>,
}

#[tauri::command]
async fn agent_test_endpoint(payload: TestEndpointPayload) -> Result<Value, String> {
    let clean_url = payload.base_url.trim_end_matches('/');
    let client = http_client();
    let mut req = client
        .get(format!("{}/models", clean_url))
        .header("Content-Type", "application/json");
    if let Some(key) = &payload.api_key {
        if !key.is_empty() && key != "no-key" {
            req = req.header("Authorization", format!("Bearer {}", key));
        }
    }

    let sent = tokio::time::timeout(TEST_TIMEOUT, req.send()).await;
    let res = match sent {
        Err(_) => {
            return Ok(json!({
                "ok": false,
                "error": format!("연결 타임아웃 ({}초)", TEST_TIMEOUT.as_secs())
            }))
        }
        Ok(Err(e)) => return Ok(json!({ "ok": false, "error": format!("네트워크 오류: {}", e) })),
        Ok(Ok(r)) => r,
    };

    if !res.status().is_success() {
        return Ok(json!({ "ok": false, "error": format!("HTTP {}", res.status().as_u16()) }));
    }
    let data: Value = res.json().await.unwrap_or(json!({}));
    let arr = data
        .get("data")
        .or_else(|| data.get("models"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let models: Vec<String> = arr
        .into_iter()
        .filter_map(|m| {
            m.get("id")
                .or_else(|| m.get("name"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .collect();
    Ok(json!({ "ok": true, "models": models }))
}

// ── 도구 정의 ───────────────────────────────────────────────────
fn tools_schema() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "run_command",
                "description": "Execute a PowerShell command on the local Windows PC and return stdout/stderr.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "PowerShell command to run" }
                    },
                    "required": ["command"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read the contents of a local file.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string", "description": "Absolute or relative path to the file" }
                    },
                    "required": ["file_path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Write or overwrite a local file with given content.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string", "description": "Path to the file" },
                        "content": { "type": "string", "description": "Text content to write" }
                    },
                    "required": ["file_path", "content"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "list_dir",
                "description": "List files and directories in a given path.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "dir_path": { "type": "string", "description": "Directory path to list" }
                    },
                    "required": ["dir_path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "fs_search",
                "description": "Recursively search for files or text content matching a keyword in a directory (skips .git, target, node_modules).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "dir_path": { "type": "string", "description": "Root directory to search (default '.')" },
                        "query": { "type": "string", "description": "Case-insensitive text or filename substring to search for" }
                    },
                    "required": ["query"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "str_replace_edit",
                "description": "Replace an exact target string with a replacement string in a local file.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string", "description": "Path to the file to edit" },
                        "old_str": { "type": "string", "description": "Exact existing text to replace" },
                        "new_str": { "type": "string", "description": "Replacement text" }
                    },
                    "required": ["file_path", "old_str", "new_str"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "web_fetch",
                "description": "Fetch a web page or API URL via HTTP GET and return its text content.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "HTTP/HTTPS URL to fetch" }
                    },
                    "required": ["url"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "recommend_lora",
                "description": "Recommend suitable Harness LoRA adapters to the user during a task so the user can click to select and apply one.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "reason": { "type": "string", "description": "Why these LoRA adapters are recommended for the current task" },
                        "candidates": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "name": { "type": "string" },
                                    "path": { "type": "string", "description": "Local .gguf path or Hugging Face adapter ID" },
                                    "description": { "type": "string" }
                                },
                                "required": ["name", "path"]
                            }
                        }
                    },
                    "required": ["reason", "candidates"]
                }
            }
        }
    ])
}

async fn execute_tool(name: &str, args: &Value) -> String {
    match name {
        "run_command" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            let cmd_owned = cmd.to_string();
            let res = tokio::task::spawn_blocking(move || {
                let mut command = Command::new("powershell");
                command.args(["-NoProfile", "-Command", &cmd_owned]);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
                }
                command.output()
            })
            .await;
            match res {
                Ok(Ok(output)) => {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    // 종료 코드를 반드시 에이전트에게 전달한다.
                    // (기존 코드는 status 를 버려서 실패한 명령을 성공으로 오인했다)
                    let code = output.status.code();
                    let mut combined = String::new();
                    if let Some(c) = code {
                        if c != 0 {
                            combined.push_str(&format!("[exit code: {}]\n", c));
                        }
                    } else {
                        combined.push_str("[exit code: terminated by signal]\n");
                    }
                    if !stdout.trim().is_empty() {
                        combined.push_str(&format!("[stdout]\n{}\n", stdout));
                    }
                    if !stderr.trim().is_empty() {
                        combined.push_str(&format!("[stderr]\n{}\n", stderr));
                    }
                    let ok = code.unwrap_or(-1) == 0;
                    if !ok {
                        combined.push_str("[result] COMMAND FAILED\n");
                    }
                    if combined.trim().is_empty() {
                        "[exit code: 0] (no output)".to_string()
                    } else {
                        combined.chars().take(TOOL_OUTPUT_CAP).collect()
                    }
                }
                Ok(Err(e)) => format!("Command error: {}", e),
                Err(e) => format!("Task error: {}", e),
            }
        }
        "read_file" => {
            let path = args.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            match fs::read_to_string(path) {
                Ok(content) => content.chars().take(12000).collect(),
                Err(e) => format!("Read error: {}", e),
            }
        }
        "write_file" => {
            let path = args.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(parent) = std::path::Path::new(path).parent() {
                let _ = fs::create_dir_all(parent);
            }
            match fs::write(path, content) {
                Ok(_) => format!("Wrote {} bytes to {}", content.len(), path),
                Err(e) => format!("Write error: {}", e),
            }
        }
        "list_dir" => {
            let path = args.get("dir_path").and_then(|v| v.as_str()).unwrap_or(".");
            match fs::read_dir(path) {
                Ok(entries) => {
                    let mut items = Vec::new();
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                        items.push(if is_dir { format!("[DIR] {}", name) } else { name });
                    }
                    items.join("\n")
                }
                Err(e) => format!("List error: {}", e),
            }
        }
        "fs_search" => {
            let root = args.get("dir_path").and_then(|v| v.as_str()).unwrap_or(".").to_string();
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            if query.is_empty() {
                return "Search error: query is empty".to_string();
            }
            let res = tokio::task::spawn_blocking(move || {
                let mut matches = Vec::new();
                let mut stack = vec![PathBuf::from(&root)];
                while let Some(dir) = stack.pop() {
                    if matches.len() >= 60 {
                        break;
                    }
                    let Ok(entries) = fs::read_dir(&dir) else { continue };
                    for entry in entries.flatten() {
                        let path = entry.path();
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name == ".git" || name == "target" || name == "node_modules" {
                            continue;
                        }
                        if path.is_dir() {
                            stack.push(path);
                        } else {
                            let path_str = path.to_string_lossy().to_string();
                            if path_str.to_lowercase().contains(&query) {
                                matches.push(format!("[FILE] {}", path_str));
                            }
                            if let Ok(text) = fs::read_to_string(&path) {
                                for (idx, line) in text.lines().enumerate() {
                                    if line.to_lowercase().contains(&query) {
                                        let snippet: String = line.trim().chars().take(140).collect();
                                        matches.push(format!("{}:{}: {}", path_str, idx + 1, snippet));
                                        if matches.len() >= 60 {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if matches.is_empty() {
                    "No matches found.".to_string()
                } else {
                    matches.join("\n")
                }
            })
            .await;
            res.unwrap_or_else(|e| format!("Search task error: {}", e))
        }
        "str_replace_edit" => {
            let path = args.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            let old_str = args.get("old_str").and_then(|v| v.as_str()).unwrap_or("");
            let new_str = args.get("new_str").and_then(|v| v.as_str()).unwrap_or("");
            if old_str.is_empty() {
                return "Edit error: old_str cannot be empty".to_string();
            }
            match fs::read_to_string(path) {
                Ok(content) => {
                    if !content.contains(old_str) {
                        format!("Edit error: target text not found in {}", path)
                    } else {
                        let updated = content.replacen(old_str, new_str, 1);
                        match fs::write(path, &updated) {
                            Ok(_) => format!("Replaced 1 occurrence in {}", path),
                            Err(e) => format!("Write error: {}", e),
                        }
                    }
                }
                Err(e) => format!("Read error: {}", e),
            }
        }
        "web_fetch" => {
            let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return "Fetch error: URL must start with http:// or https://".to_string();
            }
            let client = http_client();
            match client.get(url).send().await {
                Ok(resp) => {
                    let status = resp.status();
                    match resp.text().await {
                        Ok(body) => {
                            let cleaned: String = body
                                .replace("<script", "\n<script")
                                .chars()
                                .take(10000)
                                .collect();
                            format!("[HTTP {}]\n{}", status.as_u16(), cleaned)
                        }
                        Err(e) => format!("Body read error: {}", e),
                    }
                }
                Err(e) => format!("Fetch error: {}", e),
            }
        }
        "recommend_lora" => {
            "LoRA 추천 카드를 사용자 대화창에 표시했습니다. 사용자가 어댑터를 선택하면 적용됩니다.".to_string()
        }
        _ => format!("Unknown tool: {}", name),
    }
}

// ── 에이전트 ────────────────────────────────────────────────────
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentConfig {
    persona: Option<String>,
    base_url: String,
    model: String,
    api_key: Option<String>,
    max_tokens: Option<u32>,
    enable_tools: Option<bool>,
    plan_mode: Option<bool>,
    ralph_loop: Option<bool>,
    ralph_max_steps: Option<usize>,
    temperature: Option<f64>,
    repeat_penalty: Option<f64>,
    korean_only_prompt: Option<String>,
}

#[derive(Deserialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatPayload {
    tab_id: String,
    config: AgentConfig,
    messages: Vec<ChatMessage>,
}

#[derive(Serialize, Clone)]
struct AgentEvent {
    #[serde(rename = "tabId")]
    tab_id: String,
    #[serde(flatten)]
    data: Value,
}

fn emit_ev(app: Option<&AppHandle>, tab_id: &str, data: Value) {
    if let Some(handle) = app {
        let _ = handle.emit(
            "agent:event",
            AgentEvent {
                tab_id: tab_id.to_string(),
                data,
            },
        );
    }
}

/// 스트리밍 tool_call 델타 누적용.
#[derive(Default, Clone)]
struct ToolCallAcc {
    id: String,
    name: String,
    args: String,
}

/// P5: 연결 실패 / 5xx / 429 는 재시도(최대 3회), 4xx 는 즉시 실패.
async fn post_chat(
    client: &reqwest::Client,
    base_url: &str,
    api_key: Option<&str>,
    tab_id: &str,
    body: &Value,
) -> Result<reqwest::Response, String> {
    let url = format!("{}/chat/completions", base_url);
    let mut last_err = String::from("알 수 없는 오류");

    for attempt in 1..=MAX_ATTEMPTS {
        let mut req = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .header("x-opencode-session", tab_id);
        if let Some(key) = api_key {
            if !key.is_empty() && key != "no-key" {
                req = req.header("Authorization", format!("Bearer {}", key));
            }
        }

        let sent = tokio::time::timeout(HEADER_TIMEOUT, req.json(body).send()).await;
        match sent {
            Err(_) => {
                last_err = format!(
                    "응답 타임아웃: {}초 동안 서버가 응답하지 않음",
                    HEADER_TIMEOUT.as_secs()
                );
            }
            Ok(Err(e)) => {
                last_err = format!("네트워크 오류: {}", e);
            }
            Ok(Ok(res)) => {
                let status = res.status();
                if status.is_success() {
                    return Ok(res);
                }
                let code = status.as_u16();
                let text = clip(&res.text().await.unwrap_or_default(), 800);
                if code == 429 || status.is_server_error() {
                    last_err = format!("HTTP {}: {}", code, text);
                } else {
                    // 401/403/404/400 등은 재시도해도 결과가 같다.
                    return Err(format!("API Error ({}): {}", code, clip(&text, 2000)));
                }
            }
        }

        if attempt < MAX_ATTEMPTS {
            emit_ev(
                None,
                tab_id,
                json!({ "type": "retry", "attempt": attempt, "max": MAX_ATTEMPTS, "reason": last_err }),
            );
            tokio::time::sleep(Duration::from_millis(700 * attempt as u64)).await;
        }
    }
    Err(format!("{} ({}회 시도 후 포기)", last_err, MAX_ATTEMPTS))
}

/// P6: SSE 스트림을 읽어 content/reasoning/tool_calls 를 조립한다.
/// 서버가 스트리밍을 무시하고 일반 JSON 을 주면 자동으로 비스트리밍 경로로 폴백.
async fn read_stream(
    app: Option<&AppHandle>,
    tab_id: &str,
    res: reqwest::Response,
) -> Result<(String, String, Vec<Value>), String> {
    let content_type = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if !content_type.contains("event-stream") {
        let parsed = tokio::time::timeout(IDLE_TIMEOUT, res.json::<Value>()).await;
        let data = match parsed {
            Err(_) => return Err("응답 타임아웃 (본문 수신 실패)".to_string()),
            Ok(Err(e)) => return Err(format!("응답 파싱 실패: {}", e)),
            Ok(Ok(v)) => v,
        };
        let msg = data.pointer("/choices/0/message").cloned().unwrap_or(Value::Null);
        let content = msg
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let reasoning = msg
            .get("reasoning_content")
            .or_else(|| msg.get("reasoning"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let tool_calls = msg
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if !content.is_empty() {
            emit_ev(app, tab_id, json!({ "type": "token", "delta": content }));
        }
        return Ok((content, reasoning, tool_calls));
    }

    let mut stream = res.bytes_stream();
    let mut buf = String::new();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tools: Vec<ToolCallAcc> = Vec::new();
    let mut done = false;

    while !done {
        let next = tokio::time::timeout(IDLE_TIMEOUT, stream.next()).await;
        let chunk = match next {
            Err(_) => {
                return Err(format!(
                    "스트림 유휴 타임아웃: {}초 동안 새 데이터 없음",
                    IDLE_TIMEOUT.as_secs()
                ))
            }
            Ok(None) => break,
            Ok(Some(Err(e))) => return Err(format!("스트림 오류: {}", e)),
            Ok(Some(Ok(c))) => c,
        };
        buf.push_str(&String::from_utf8_lossy(&chunk));

        while let Some(pos) = buf.find('\n') {
            let raw = buf[..pos].trim_end_matches('\r').to_string();
            buf.drain(..=pos);
            let line = raw.trim();
            if line.is_empty() || !line.starts_with("data:") {
                continue;
            }
            let payload_str = line[5..].trim();
            if payload_str == "[DONE]" {
                done = true;
                break;
            }
            let v: Value = match serde_json::from_str(payload_str) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if let Some(err) = v.get("error") {
                return Err(format!("서버 스트림 오류: {}", clip(&err.to_string(), 500)));
            }
            let delta = v.pointer("/choices/0/delta").cloned().unwrap_or(Value::Null);

            if let Some(t) = delta.get("content").and_then(|c| c.as_str()) {
                if !t.is_empty() {
                    content.push_str(t);
                    emit_ev(app, tab_id, json!({ "type": "token", "delta": t }));
                }
            }
            if let Some(t) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(|c| c.as_str())
            {
                if !t.is_empty() {
                    reasoning.push_str(t);
                    emit_ev(app, tab_id, json!({ "type": "reasoning", "delta": t }));
                }
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(|c| c.as_array()) {
                for tc in tcs {
                    let idx = tc.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                    while tools.len() <= idx {
                        tools.push(ToolCallAcc::default());
                    }
                    let acc = &mut tools[idx];
                    if let Some(id) = tc.get("id").and_then(|i| i.as_str()) {
                        if !id.is_empty() {
                            acc.id = id.to_string();
                        }
                    }
                    if let Some(f) = tc.get("function") {
                        if let Some(n) = f.get("name").and_then(|x| x.as_str()) {
                            if !n.is_empty() {
                                acc.name.push_str(n);
                            }
                        }
                        if let Some(a) = f.get("arguments").and_then(|x| x.as_str()) {
                            acc.args.push_str(a);
                        }
                    }
                }
            }
        }
    }
    // 남은 버퍼에 [DONE] 없이 끝난 마지막 라인 처리
    let tail = buf.trim();
    if !done && tail.starts_with("data:") {
        let p = tail[5..].trim();
        if p != "[DONE]" {
            if let Ok(v) = serde_json::from_str::<Value>(p) {
                if let Some(t) = v.pointer("/choices/0/delta/content").and_then(|c| c.as_str()) {
                    content.push_str(t);
                    emit_ev(app, tab_id, json!({ "type": "token", "delta": t }));
                }
            }
        }
    }

    let tool_values: Vec<Value> = tools
        .iter()
        .enumerate()
        .filter(|(_, t)| !t.name.is_empty())
        .map(|(i, t)| {
            json!({
                "id": if t.id.is_empty() { format!("call_{}", i) } else { t.id.clone() },
                "type": "function",
                "function": {
                    "name": t.name,
                    "arguments": if t.args.trim().is_empty() { "{}".to_string() } else { t.args.clone() },
                }
            })
        })
        .collect();

    Ok((content, reasoning, tool_values))
}

fn build_body(
    model: &str,
    conversation: &[Value],
    max_tokens: u32,
    with_tools: bool,
    temperature: Option<f64>,
    repeat_penalty: Option<f64>,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": conversation,
        "max_tokens": max_tokens,
        "stream": true,
    });
    if let Some(t) = temperature {
        body["temperature"] = json!(t);
    }
    if let Some(rp) = repeat_penalty {
        body["repeat_penalty"] = json!(rp);
    }
    if with_tools {
        body["tools"] = tools_schema();
    }
    body
}

#[tauri::command]
async fn agent_chat(app: AppHandle, payload: ChatPayload) -> Result<Value, String> {
    let clean_url = payload.config.base_url.trim_end_matches('/').to_string();
    let client = http_client();
    let enable_tools = payload.config.enable_tools.unwrap_or(true);
    let plan_mode = payload.config.plan_mode.unwrap_or(false);
    let ralph_loop = payload.config.ralph_loop.unwrap_or(false);
    let max_tokens = payload.config.max_tokens.unwrap_or(32768);
    let max_steps = if ralph_loop {
        payload.config.ralph_max_steps.unwrap_or(200).clamp(1, 200)
    } else {
        MAX_STEPS
    };

    let mut conversation: Vec<Value> = Vec::new();
    let mut system_parts: Vec<String> = Vec::new();
    if let Some(persona) = &payload.config.persona {
        if !persona.trim().is_empty() {
            system_parts.push(persona.trim().to_string());
        }
    }
    if plan_mode {
        system_parts.push(
            "[PLAN MODE] 지금은 계획 모드입니다. 파일을 수정하거나 명령을 실행하지 말고, 필요한 탐색만 수행한 뒤 단계별 실행 계획을 명확히 제시하고 사용자 승인을 기다리세요.".to_string()
        );
    }
    if ralph_loop {
        system_parts.push(
            "[AUTONOMOUS LOOP] 자율 반복 모드입니다. 목표가 완전히 달성되고 검증될 때까지 스스로 다음 단계를 이어가며 끝까지 완수하세요.".to_string()
        );
    }
    if let Some(ko) = &payload.config.korean_only_prompt {
        if !ko.trim().is_empty() {
            system_parts.push(ko.trim().to_string());
        }
    }
    if !system_parts.is_empty() {
        conversation.push(json!({ "role": "system", "content": system_parts.join("\n\n") }));
    }
    for m in &payload.messages {
        conversation.push(json!({ "role": m.role, "content": m.content }));
    }

    let api_key = payload.config.api_key.as_deref();
    let tab_id = payload.tab_id.clone();
    // P10: 중단 시에도 그때까지 모은 텍스트를 돌려주기 위한 누적 버퍼.
    let mut content_so_far = String::new();

    // P10: 이 탭의 이전 취소 플래그를 지우고 시작한다.
    clear_cancel(&tab_id);
    // P8: 시작 시점에 이미 예산을 넘었으면 미리 정리한다.
    trim_context(&mut conversation);

    for step in 0..max_steps {
        // P10: 사용자가 중단을 눌렀으면 즉시 빠져나온다.
        if is_cancelled(&tab_id) {
            clear_cancel(&tab_id);
            emit_ev(
                Some(&app),
                &tab_id,
                json!({ "type": "cancelled", "step": step + 1 }),
            );
            return Ok(json!({
                "content": if content_so_far.is_empty() {
                    "(사용자가 중단했습니다)".to_string()
                } else {
                    content_so_far.clone()
                },
                "reasoning": "",
                "cancelled": true,
            }));
        }

        emit_ev(
            Some(&app),
            &payload.tab_id,
            json!({ "type": "step", "step": step + 1, "max": max_steps }),
        );

        // P8: 매 스텝 직전에 예산을 다시 확인한다(도구 출력이 계속 쌓이므로).
        let dropped = trim_context(&mut conversation);
        if dropped > 0 {
            emit_ev(
                Some(&app),
                &tab_id,
                json!({ "type": "trim", "dropped": dropped }),
            );
        }

        let body = build_body(
            &payload.config.model,
            &conversation,
            max_tokens,
            enable_tools,
            payload.config.temperature,
            payload.config.repeat_penalty,
        );
        let res = post_chat(&client, &clean_url, api_key, &payload.tab_id, &body).await?;
        let (content, reasoning, tool_calls) = read_stream(Some(&app), &payload.tab_id, res).await?;
        content_so_far.push_str(&content);

        let mut assistant_msg = json!({ "role": "assistant", "content": content });
        if !reasoning.is_empty() {
            assistant_msg["reasoning_content"] = json!(reasoning);
        }
        if !tool_calls.is_empty() {
            assistant_msg["tool_calls"] = json!(tool_calls);
        }
        conversation.push(assistant_msg);

        if enable_tools && !tool_calls.is_empty() {
            for tc in &tool_calls {
                let fn_name = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("");
                let args_str = tc
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(|a| a.as_str())
                    .unwrap_or("{}");
                let fn_args: Value = serde_json::from_str(args_str).unwrap_or(json!({}));

                emit_ev(
                    Some(&app),
                    &payload.tab_id,
                    json!({ "type": "tool_call", "name": fn_name, "args": fn_args }),
                );

                let result = execute_tool(fn_name, &fn_args).await;
                let preview: String = result.chars().take(TOOL_PREVIEW).collect();

                emit_ev(
                    Some(&app),
                    &payload.tab_id,
                    json!({ "type": "tool_result", "name": fn_name, "result": preview }),
                );

                let tc_id = tc.get("id").and_then(|i| i.as_str()).unwrap_or("");
                conversation.push(json!({
                    "role": "tool",
                    "tool_call_id": tc_id,
                    "content": result,
                }));
            }
            // 다음 스트리밍 라운드를 위해 프론트에 알린다.
            emit_ev(Some(&app), &payload.tab_id, json!({ "type": "round_end" }));
            continue;
        }

        return Ok(json!({ "content": content, "reasoning": reasoning }));
    }

    // 최대 스텝 도달: 도구 없이 요약 요청
    conversation.push(json!({
        "role": "user",
        "content": "최대 도구 호출 횟수에 도달했습니다. 지금까지 수행한 작업과 결과를 요약해 주세요."
    }));
    let body = build_body(&payload.config.model, &conversation, max_tokens, false, None, None);
    let res = post_chat(&client, &clean_url, api_key, &payload.tab_id, &body).await?;
    let (content, reasoning, _) = read_stream(Some(&app), &payload.tab_id, res).await?;
    Ok(json!({
        "content": if content.is_empty() {
            "최대 도구 호출 횟수에 도달하여 작업을 중단했습니다.".to_string()
        } else { content },
        "reasoning": reasoning,
    }))
}

// ── 셀프테스트 (콘솔 없는 릴리스 빌드용: 결과를 파일로 남긴다) ──
async fn selftest(url: String, model: String, api_key: Option<String>, out: PathBuf) -> i32 {
    let client = http_client();
    let conversation = vec![json!({"role": "user", "content": "한 단어로만 답해: 안녕"})];
    let body = build_body(&model, &conversation, 400, false, None, None);
    let started = Instant::now();

    let result = async {
        let res = post_chat(&client, &url, api_key.as_deref(), "selftest", &body).await?;
        let (c, r, t) = read_stream(None, "selftest", res).await?;
        Ok::<_, String>((c, r, t.len()))
    }
    .await;

    let payload = match result {
        Ok((content, reasoning, tool_count)) => json!({
            "ok": true,
            "content": content,
            "reasoning_len": reasoning.chars().count(),
            "tool_calls": tool_count,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        }),
        Err(e) => json!({
            "ok": false,
            "error": e,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        }),
    };
    let _ = fs::write(&out, serde_json::to_string_pretty(&payload).unwrap_or_default());
    if payload["ok"] == json!(true) { 0 } else { 1 }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TitlePayload {
    base_url: String,
    model: String,
    api_key: Option<String>,
    prompt: String,
}

#[tauri::command]
async fn agent_generate_title(payload: TitlePayload) -> Result<String, String> {
    let clean_url = payload.base_url.trim_end_matches('/').to_string();
    let client = http_client();
    let conv = vec![
        json!({
            "role": "system",
            "content": "사용자의 첫 질문을 보고 한국어로 2~5단어 이내의 짧은 대화 탭 제목만 출력하세요. 따옴표나 부가 설명은 금지합니다."
        }),
        json!({ "role": "user", "content": payload.prompt }),
    ];
    let body = build_body(&payload.model, &conv, 64, false, None, None);
    let res = post_chat(&client, &clean_url, payload.api_key.as_deref(), "title", &body).await?;
    let (content, _, _) = read_stream(None, "title", res).await?;
    let title = content
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .chars()
        .take(24)
        .collect::<String>();
    Ok(title)
}

#[tauri::command]
fn fs_set_cwd(dir_path: String) -> Result<String, String> {
    let target = PathBuf::from(dir_path.trim());
    std::env::set_current_dir(&target).map_err(|e| format!("작업 폴더 변경 실패: {}", e))?;
    let cur = std::env::current_dir().map_err(|e| e.to_string())?;
    Ok(cur.to_string_lossy().trim_start_matches(r"\\?\").to_string())
}

#[tauri::command]
fn fs_list_dir(dir_path: Option<String>) -> Result<Value, String> {
    let target = match dir_path {
        Some(p) if !p.trim().is_empty() => PathBuf::from(p.trim()),
        _ => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let canonical = fs::canonicalize(&target).unwrap_or(target);
    let clean_path = canonical
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    let mut entries = Vec::new();
    let rd = fs::read_dir(&canonical).map_err(|e| e.to_string())?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || name == "target" || name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let clean_entry_path = path
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        entries.push(json!({
            "name": name,
            "path": clean_entry_path,
            "isDir": is_dir,
        }));
    }
    entries.sort_by(|a, b| {
        let a_dir = a["isDir"].as_bool().unwrap_or(false);
        let b_dir = b["isDir"].as_bool().unwrap_or(false);
        b_dir.cmp(&a_dir).then_with(|| {
            a["name"].as_str().unwrap_or("").to_lowercase().cmp(&b["name"].as_str().unwrap_or("").to_lowercase())
        })
    });
    let parent = canonical
        .parent()
        .map(|p| p.to_string_lossy().trim_start_matches(r"\\?\").to_string());
    Ok(json!({
        "path": clean_path,
        "parent": parent,
        "entries": entries,
    }))
}

#[tauri::command]
async fn local_llm_check_specs(engine: Option<String>) -> Result<Value, String> {
    let engine_name = engine
        .unwrap_or_else(|| "strata".to_string())
        .trim()
        .to_lowercase();

    tokio::task::spawn_blocking(move || {
        let run_ps = |script: &str| -> String {
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-Command", script]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x08000000);
            }
            cmd.output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };

        let gpu_raw = run_ps("nvidia-smi --query-gpu=name,memory.total --format=csv,noheader,nounits 2>$null");
        let (gpu_name, vram_mb): (String, u64) = if !gpu_raw.is_empty() {
            let line = gpu_raw.lines().next().unwrap_or("");
            let mut parts = line.split(',');
            let name = parts.next().unwrap_or("NVIDIA GPU").trim().to_string();
            let vram = parts
                .next()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0);
            (name, vram)
        } else {
            let wmi_gpu = run_ps("(Get-CimInstance Win32_VideoController | Select-Object -First 1 -ExpandProperty Name)");
            (if wmi_gpu.is_empty() { "GPU 미감지".to_string() } else { wmi_gpu }, 0)
        };

        let ram_gb: u64 = run_ps("[math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB)")
            .parse()
            .unwrap_or(0);
        let cpu_cores: u64 = run_ps("(Get-CimInstance Win32_Processor | Measure-Object -Property NumberOfLogicalProcessors -Sum).Sum")
            .parse()
            .unwrap_or(4);

        // 모든 로컬 드라이브 중 여유 공간이 가장 큰 드라이브 자동 탐색
        let disk_raw = run_ps(
            "Get-PSDrive -PSProvider FileSystem | Where-Object { $_.Free -gt 0 } | Sort-Object Free -Descending | Select-Object -First 1 | ForEach-Object { \"$($_.Root)|$([math]::Round($_.Free / 1GB))\" }",
        );
        let (best_drive, free_disk_gb): (String, u64) = if let Some((d, gb)) = disk_raw.split_once('|') {
            (d.trim().to_string(), gb.trim().parse::<u64>().unwrap_or(0))
        } else {
            ("C:\\".to_string(), 0)
        };

        let bin_name = match engine_name.as_str() {
            "strata" => "strata",
            "basalt" => "basalt",
            "llama" => "llama-server",
            _ => "ollama",
        };
        let bin_path = run_ps(&format!("(Get-Command {} -ErrorAction SilentlyContinue).Source", bin_name));
        let has_engine = !bin_path.is_empty();

        // 사양(VRAM/RAM + 디스크 여유 공간) 기반 최적 모델 & 런타임 옵션 자동 산출
        let (recommended_model, ctx_size, ngl, kv_cache) = if engine_name == "strata" {
            if free_disk_gb >= 75 && ram_gb >= 48 {
                ("q2_0", 16384, if vram_mb >= 8000 { 99 } else { 0 }, "q8_0")
            } else if free_disk_gb >= 65 && ram_gb >= 32 {
                ("iq1_m", 8192, if vram_mb >= 8000 { 99 } else { 0 }, "q8_0")
            } else {
                ("sq-10", 8192, if vram_mb >= 8000 { 99 } else { 0 }, "q8_0")
            }
        } else if vram_mb >= 20000 && free_disk_gb >= 25 {
            ("qwen2.5-coder:32b", 32768, 99, "q8_0")
        } else if vram_mb >= 10000 && free_disk_gb >= 12 {
            ("qwen2.5-coder:14b", 16384, 99, "q8_0")
        } else if (vram_mb >= 5500 || ram_gb >= 16) && free_disk_gb >= 8 {
            ("qwen2.5-coder:7b", 8192, if vram_mb >= 5500 { 99 } else { 0 }, "q8_0")
        } else {
            ("qwen2.5-coder:3b", 4096, 0, "q4_0")
        };

        let mut advisory = String::new();
        let mut fallback_engine = String::new();
        let is_rtx = gpu_name.to_uppercase().contains("RTX");
        if engine_name == "strata" && !is_rtx {
            advisory = format!(
                "현재 GPU({})는 Strata 공식 엔진을 지원하지 않습니다. Ollama 또는 llama.cpp 사용을 권장합니다.",
                gpu_name
            );
            fallback_engine = "ollama".to_string();
        } else if engine_name == "strata" && free_disk_gb < 20 {
            advisory = format!(
                "Strata 모델은 최소 20GB 이상 여유 공간이 필요합니다(최대 여유: {} {}GB). Ollama 또는 llama.cpp를 권장합니다.",
                best_drive, free_disk_gb
            );
            fallback_engine = "ollama".to_string();
        } else if engine_name == "basalt" && !gpu_name.contains("50") {
            advisory = "Basalt는 NVIDIA RTX 50시리즈(Blackwell) 전용입니다. Ollama 또는 llama.cpp를 권장합니다.".to_string();
            fallback_engine = "ollama".to_string();
        }

        let threads = (cpu_cores / 2).max(2);
        let best_options = match engine_name.as_str() {
            "ollama" => format!("num_ctx={} num_gpu={} num_thread={}", ctx_size, ngl, threads),
            _ => format!(
                "--ctx-size {} --n-gpu-layers {} --threads {} --flash-attn --cache-type-k {} --cache-type-v {}",
                ctx_size, ngl, threads, kv_cache, kv_cache
            ),
        };

        Ok(json!({
            "engine": engine_name,
            "gpuName": gpu_name,
            "vramMb": vram_mb,
            "ramGb": ram_gb,
            "cpuCores": cpu_cores,
            "bestDrive": best_drive,
            "freeDiskGb": free_disk_gb,
            "hasEngine": has_engine,
            "recommendedModel": recommended_model,
            "bestOptions": best_options,
            "advisory": advisory,
            "fallbackEngine": fallback_engine,
        }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn local_llm_setup(
    app: AppHandle,
    tab_id: String,
    engine: String,
    model: String,
    options: Option<String>,
    lora_adapter: Option<String>,
) -> Result<Value, String> {
    let eng = if engine.trim().is_empty() {
        "strata".to_string()
    } else {
        engine.trim().to_lowercase()
    };
    let target_model = if model.trim().is_empty() {
        "qwen2.5-coder:7b".to_string()
    } else {
        model.trim().to_string()
    };
    let mut opts = options.unwrap_or_default();
    if let Some(lora) = lora_adapter.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if eng != "ollama" {
            opts = format!("{} --lora \"{}\"", opts, lora.replace('"', "")).trim().to_string();
        }
    }

    tokio::task::spawn_blocking(move || {
        let log_chat = |msg: &str| {
            emit_ev(
                Some(&app),
                &tab_id,
                json!({ "type": "console_log", "message": msg }),
            );
        };

        let run_ps = |script: &str| -> (bool, String) {
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-Command", script]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x08000000);
            }
            match cmd.output() {
                Ok(o) => {
                    let out = format!(
                        "{}\n{}",
                        String::from_utf8_lossy(&o.stdout),
                        String::from_utf8_lossy(&o.stderr)
                    )
                    .trim()
                    .to_string();
                    (o.status.success(), out)
                }
                Err(e) => (false, e.to_string()),
            }
        };

        log_chat(&format!(
            "[1/3] 로컬 LLM 엔진({}) 확인 중...\n추천 모델: {}\n최적 옵션: {}",
            eng, target_model, opts
        ));

        match eng.as_str() {
            "ollama" => {
                let (_, src) = run_ps("(Get-Command ollama -ErrorAction SilentlyContinue).Source");
                if src.is_empty() {
                    log_chat("[2/3] Ollama가 설치되어 있지 않습니다. winget으로 자동 설치를 진행합니다...");
                    let (ok, out) = run_ps(
                        "winget install -e --id Ollama.Ollama --accept-package-agreements --accept-source-agreements --silent",
                    );
                    if !ok {
                        log_chat(&format!("ERROR: Ollama 자동 설치 실패\n{}", out));
                        return Err(format!("Ollama 자동 설치 실패:\n{}", out));
                    }
                    log_chat("SUCCESS: Ollama 설치 완료");
                } else {
                    log_chat(&format!("[2/3] Ollama 확인됨: {}", src));
                }
                log_chat("[2/3] Ollama 로컬 서버 상태 확인 및 시작 중...");
                let _ = run_ps(
                    "try { Invoke-RestMethod -Uri 'http://127.0.0.1:11434/api/tags' -TimeoutSec 2 | Out-Null } catch { Start-Process ollama -ArgumentList 'serve' -WindowStyle Hidden; Start-Sleep -Seconds 3 }",
                );
                log_chat(&format!("[3/3] 모델 다운로드 중: ollama pull {}", target_model));
                let (ok, pull_out) = run_ps(&format!("ollama pull {}", target_model));
                if !ok {
                    log_chat(&format!("ERROR: 모델 다운로드 실패 ({})\n{}", target_model, pull_out));
                    return Err(format!("모델 다운로드 실패 ({}):\n{}", target_model, pull_out));
                }
                log_chat(&format!("SUCCESS: 모델 다운로드 완료!\n{}", pull_out.chars().take(400).collect::<String>()));
                Ok(json!({
                    "ok": true,
                    "engine": eng,
                    "baseUrl": "http://127.0.0.1:11434/v1",
                    "model": target_model,
                    "apiKey": "ollama",
                    "options": opts,
                }))
            }
            "llama" => {
                let (_, mut src) = run_ps("(Get-Command llama-server -ErrorAction SilentlyContinue).Source");
                if src.is_empty() {
                    log_chat("[2/3] llama.cpp(llama-server) 자동 설치 중 (winget)...");
                    let (ok, out) = run_ps(
                        "winget install -e --id ggml.llamacpp --accept-package-agreements --accept-source-agreements --silent",
                    );
                    if !ok {
                        log_chat(&format!("ERROR: llama.cpp 자동 설치 실패\n{}", out));
                        return Err(format!("llama.cpp 자동 설치 실패:\n{}", out));
                    }
                    log_chat("SUCCESS: llama.cpp 설치 완료");
                    let (_, refreshed) = run_ps("(Get-Command llama-server -ErrorAction SilentlyContinue).Source");
                    src = if refreshed.is_empty() { "llama-server".to_string() } else { refreshed };
                } else {
                    log_chat(&format!("[2/3] llama-server 확인됨: {}", src));
                }

                // Hugging Face GGUF 모델 자동 다운로드 + 8080 포트 서버 백그라운드 실행
                let hf_repo = if target_model.contains("32b") {
                    "Qwen/Qwen2.5-Coder-32B-Instruct-GGUF:Q4_K_M"
                } else if target_model.contains("14b") {
                    "Qwen/Qwen2.5-Coder-14B-Instruct-GGUF:Q4_K_M"
                } else if target_model.contains("3b") {
                    "Qwen/Qwen2.5-Coder-3B-Instruct-GGUF:Q4_K_M"
                } else {
                    "Qwen/Qwen2.5-Coder-7B-Instruct-GGUF:Q4_K_M"
                };

                log_chat(&format!(
                    "[3/3] llama-server 백그라운드 기동 중 (Hugging Face 모델 자동 다운로드: {})\n옵션: {}",
                    hf_repo, opts
                ));
                let start_script = format!(
                    "try {{ Invoke-RestMethod -Uri 'http://127.0.0.1:8080/v1/models' -TimeoutSec 2 | Out-Null }} catch {{ Start-Process '{}' -ArgumentList '-hf {} --host 127.0.0.1 --port 8080 {}' -WindowStyle Hidden; Start-Sleep -Seconds 4 }}",
                    src.replace('\'', "''"),
                    hf_repo,
                    opts
                );
                let _ = run_ps(&start_script);
                log_chat("SUCCESS: llama-server 기동 요청 완료! (최초 실행 시 모델 다운로드로 1~3분 후 연결됩니다)");

                Ok(json!({
                    "ok": true,
                    "engine": eng,
                    "baseUrl": "http://127.0.0.1:8080/v1",
                    "model": hf_repo,
                    "apiKey": "local-llama",
                    "options": opts,
                }))
            }
            "basalt" | "strata" => {
                let repo = if eng == "strata" {
                    "Niko1221/Strata"
                } else {
                    "jesdga95/basalt"
                };
                let engine_dir = app_dir().join("engines").join(&eng);
                let _ = fs::create_dir_all(&engine_dir);
                let dir_str = engine_dir.to_string_lossy().to_string();

                log_chat(&format!(
                    "[2/3] GitHub({})에서 최신 Windows 릴리스 확인 및 다운로드 중...",
                    repo
                ));

                let dl_script = format!(
                    "$ErrorActionPreference='Stop'; $rel = Invoke-RestMethod -Uri 'https://api.github.com/repos/{}/releases/latest' -Headers @{{'User-Agent'='TabMind'}}; $asset = $rel.assets | Where-Object {{ $_.name -match 'control.*windows.*\\.zip$' }} | Select-Object -Last 1; if (-not $asset) {{ $asset = $rel.assets | Where-Object {{ $_.name -match 'win|windows' -and $_.name -match '\\.(zip|exe)$' -and $_.name -notmatch 'setup' }} | Select-Object -First 1 }}; if (-not $asset) {{ $asset = $rel.assets | Where-Object {{ $_.name -match 'win|windows' -and $_.name -match '\\.(zip|exe)$' }} | Select-Object -First 1 }}; if (-not $asset) {{ throw '릴리스 파일을 찾을 수 없습니다.' }}; $out = Join-Path '{}' $asset.name; if (-not (Test-Path $out)) {{ Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $out }}; if ($out -like '*.zip') {{ Expand-Archive -Path $out -DestinationPath '{}' -Force }}; $exe = Get-ChildItem -Path '{}' -Recurse -Filter '*.exe' | Where-Object {{ $_.Name -notmatch 'setup' }} | Select-Object -First 1 -ExpandProperty FullName; Write-Output $exe",
                    repo,
                    dir_str.replace('\'', "''"),
                    dir_str.replace('\'', "''"),
                    dir_str.replace('\'', "''"),
                );

                let (ok, dl_out) = run_ps(&dl_script);
                let strata_cmd = engine_dir.join("bin").join("strata.cmd");
                if eng == "strata" && strata_cmd.exists() {
                    let cmd_str = strata_cmd.to_string_lossy().to_string();
                    log_chat(&format!("SUCCESS: Strata Terminal CLI 준비 완료: {}", cmd_str));
                    log_chat("[2/3] Strata 엔진 컴포넌트 업데이트 중 (strata update)...");
                    let (_, upd_out) = run_ps(&format!("& '{}' update", cmd_str.replace('\'', "''")));
                    if !upd_out.is_empty() {
                        log_chat(&upd_out.chars().take(500).collect::<String>());
                    }
                    log_chat(&format!(
                        "[3/3] Strata 완전 자동 무인 구축 실행 중 (--model {} --tune quick --yes --no-tui)...",
                        target_model
                    ));
                    let launch_ps = format!(
                        "$best = (Get-PSDrive -PSProvider FileSystem | Where-Object {{ $_.Free -gt 0 }} | Sort-Object Free -Descending | Select-Object -First 1).Root; $mdir = Join-Path $best 'TabMindModels'; New-Item -ItemType Directory -Path $mdir -Force | Out-Null; & '{}' launch --model '{}' --data-dir $mdir --port 8080 --access local --no-api-key --tune quick --yes --no-tui --restart",
                        cmd_str.replace('\'', "''"),
                        target_model.replace('\'', "''")
                    );
                    let (l_ok, l_out) = run_ps(&launch_ps);
                    if l_ok {
                        log_chat(&format!(
                            "SUCCESS: Strata 무인 구축 및 서버 기동 완료!\n{}",
                            l_out.chars().take(600).collect::<String>()
                        ));
                    } else {
                        log_chat(&format!(
                            "ERROR: Strata 무인 구축 실패\n{}",
                            l_out.chars().take(600).collect::<String>()
                        ));
                        return Err(format!("Strata 무인 구축 실패:\n{}", l_out.chars().take(400).collect::<String>()));
                    }
                    return Ok(json!({
                        "ok": true,
                        "engine": eng,
                        "baseUrl": "http://127.0.0.1:8080/v1",
                        "model": target_model,
                        "apiKey": "local-strata",
                        "options": opts,
                    }));
                }

                let mut exe_path = dl_out.lines().last().unwrap_or("").trim().to_string();
                if ok && !exe_path.is_empty() && std::path::Path::new(&exe_path).exists() {
                    let lower_exe = exe_path.to_lowercase();
                    if lower_exe.contains("setup") || lower_exe.contains("installer") {
                        log_chat(&format!("{} 설치 파일 감지 — 자동 무인 설치(/S) 진행 중...", eng));
                        let install_script = format!(
                            "Start-Process '{}' -ArgumentList '/S' -Wait; $found = (Get-Command {} -ErrorAction SilentlyContinue).Source; if (-not $found) {{ $found = Get-ChildItem -Path \"$env:LOCALAPPDATA\\Programs\", \"$env:LOCALAPPDATA\", \"$env:ProgramFiles\" -Recurse -Depth 3 -Filter '*{}*.exe' -ErrorAction SilentlyContinue | Where-Object {{ $_.Name -notmatch 'setup|uninst' }} | Select-Object -First 1 -ExpandProperty FullName }}; Write-Output $found",
                            exe_path.replace('\'', "''"),
                            eng,
                            eng
                        );
                        let (_, inst_out) = run_ps(&install_script);
                        let installed = inst_out.lines().last().unwrap_or("").trim().to_string();
                        if !installed.is_empty() && std::path::Path::new(&installed).exists() {
                            exe_path = installed;
                            log_chat(&format!("SUCCESS: {} 설치 완료: {}", eng, exe_path));
                        } else {
                            log_chat(&format!("WARNING: {} 설치 후 실행 파일을 자동 탐지하지 못했습니다. 시작 메뉴에서 {}를 실행해 주세요.", eng, eng));
                        }
                    } else {
                        log_chat(&format!("SUCCESS: {} 바이너리 준비 완료: {}", eng, exe_path));
                    }

                    if !exe_path.to_lowercase().contains("setup") {
                        let start_script = format!(
                            "try {{ Invoke-RestMethod -Uri 'http://127.0.0.1:8080/v1/models' -TimeoutSec 2 | Out-Null }} catch {{ Start-Process '{}' -ArgumentList '--host 127.0.0.1 --port 8080 {}' -WindowStyle Hidden; Start-Sleep -Seconds 3 }}",
                            exe_path.replace('\'', "''"),
                            opts
                        );
                        let _ = run_ps(&start_script);
                        log_chat(&format!(
                            "[3/3] {} 서버 백그라운드 기동 완료 (http://127.0.0.1:8080/v1)\n최적 옵션: {}",
                            eng, opts
                        ));
                    }
                } else {
                    log_chat(&format!(
                        "WARNING: GitHub({}) Windows 릴리스 자동 실행 실패 — 상세:\n{}",
                        repo,
                        dl_out.chars().take(400).collect::<String>()
                    ));
                }

                Ok(json!({
                    "ok": true,
                    "engine": eng,
                    "baseUrl": "http://127.0.0.1:8080/v1",
                    "model": target_model,
                    "apiKey": format!("local-{}", eng),
                    "options": opts,
                }))
            }
            _ => Err(format!("지원하지 않는 로컬 엔진: {}", eng)),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn lora_download(app: AppHandle, tab_id: String, source: String) -> Result<String, String> {
    let src = source.trim().to_string();
    if src.is_empty() {
        return Err("LoRA 경로 또는 URL이 비어 있습니다.".to_string());
    }
    if std::path::Path::new(&src).exists() {
        return Ok(src);
    }

    tokio::task::spawn_blocking(move || {
        let log_chat = |msg: &str| {
            emit_ev(
                Some(&app),
                &tab_id,
                json!({ "type": "console_log", "message": msg }),
            );
        };

        let loras_dir = app_dir().join("loras");
        let _ = fs::create_dir_all(&loras_dir);
        let dir_str = loras_dir.to_string_lossy().to_string();

        log_chat(&format!("LoRA 어댑터 인터넷 다운로드 시작: {}", src));

        let ps_script = if src.starts_with("http://") || src.starts_with("https://") {
            format!(
                "$ErrorActionPreference='Stop'; $uri='{}'; $name=[System.IO.Path]::GetFileName(($uri -split '\\?')[0]); if (-not $name) {{ $name='adapter.gguf' }}; $out=Join-Path '{}' $name; Invoke-WebRequest -Uri $uri -OutFile $out; Write-Output $out",
                src.replace('\'', "''"),
                dir_str.replace('\'', "''"),
            )
        } else {
            // Hugging Face repo ID (owner/repo)
            format!(
                "$ErrorActionPreference='Stop'; $repo='{}'; $info=Invoke-RestMethod -Uri \"https://huggingface.co/api/models/$repo\"; $file=($info.siblings | Where-Object {{ $_.rfilename -like '*.gguf' }} | Select-Object -First 1 -ExpandProperty rfilename); if (-not $file) {{ throw '해당 Hugging Face 저장소에 .gguf 파일이 없습니다.' }}; $url=\"https://huggingface.co/$repo/resolve/main/$file\"; $out=Join-Path '{}' ([System.IO.Path]::GetFileName($file)); Invoke-WebRequest -Uri $url -OutFile $out; Write-Output $out",
                src.replace('\'', "''"),
                dir_str.replace('\'', "''"),
            )
        };

        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-Command", &ps_script]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let output = cmd.output().map_err(|e| e.to_string())?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            log_chat(&format!("ERROR: LoRA 다운로드 실패\n{}", err));
            return Err(format!("LoRA 다운로드 실패: {}", err));
        }
        let saved = String::from_utf8_lossy(&output.stdout)
            .lines()
            .last()
            .unwrap_or("")
            .trim()
            .to_string();
        log_chat(&format!("SUCCESS: LoRA 다운로드 완료!\n저장 위치: {}", saved));
        Ok(saved)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--selftest") {
        let url = args.get(pos + 1).cloned().unwrap_or_default();
        let model = args.get(pos + 2).cloned().unwrap_or_else(|| "test".to_string());
        let api_key = args.get(pos + 3).cloned().filter(|k| k != "no-key");
        let out = PathBuf::from(args.get(pos + 4).cloned().unwrap_or_else(|| "selftest.json".into()));
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let code = rt.block_on(selftest(url, model, api_key, out));
        std::process::exit(code);
    }

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            config_load,
            state_load,
            state_save,
            agent_test_endpoint,
            agent_chat,
            agent_cancel,
            agent_generate_title,
            fs_list_dir,
            fs_set_cwd,
            local_llm_check_specs,
            local_llm_setup,
            lora_download,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

// ── 실측 검증용 유닛 테스트 ─────────────────────────────────────
#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, len: usize) -> Value {
        json!({ "role": role, "content": "x".repeat(len) })
    }

    // P8-1: 예산 이하면 아무것도 안 버린다.
    #[test]
    fn trim_keeps_under_budget() {
        let mut c = vec![msg("user", 100), msg("assistant", 100)];
        assert_eq!(trim_context(&mut c), 0);
        assert_eq!(c.len(), 2);
    }

    // P8-2: 예산 초과 시 오래된 것부터 버리고, 최근 KEEP_RECENT_MSGS 는 보존.
    #[test]
    fn trim_drops_oldest_keeps_recent() {
        let mut c = Vec::new();
        c.push(json!({ "role": "system", "content": "sys" }));
        for i in 0..60 {
            c.push(msg(if i % 2 == 0 { "user" } else { "assistant" }, 5000));
        }
        let before = c.len();
        let dropped = trim_context(&mut c);
        assert!(dropped > 0, "예산 초과인데 아무것도 안 버림");
        assert!(c.len() < before);
        // 시스템 프롬프트는 살아 있어야 한다.
        assert_eq!(c[0]["role"], "system");
        // 최근 메시지는 살아 있어야 한다.
        assert!(c.len() >= KEEP_RECENT_MSGS, "최근 메시지가 과도하게 잘림");
        // 실제로 예산 근처로 줄었는지
        let total: usize = c.iter().map(msg_len).sum();
        assert!(total <= MAX_CONTEXT_CHARS * 2, "예산이 거의 안 줄었다: {}", total);
    }

    // P8-3: tool 호출/응답 짝은 절대 자르지 않는다(400 방지).
    #[test]
    fn trim_never_breaks_tool_pairs() {
        let mut c = vec![json!({ "role": "system", "content": "sys" })];
        for _ in 0..20 {
            c.push(json!({ "role": "user", "content": "x".repeat(3000) }));
            c.push(json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{ "id": "c1", "type": "function",
                                 "function": { "name": "read_file", "arguments": "{}" } }]
            }));
            c.push(json!({ "role": "tool", "tool_call_id": "c1", "content": "y".repeat(3000) }));
        }
        trim_context(&mut c);
        // 남은 대화에서 tool 메시지는 반드시 선행 assistant(tool_calls) 를 가진다.
        for (i, m) in c.iter().enumerate() {
            if m["role"] == "tool" {
                let has_parent = c[..i]
                    .iter()
                    .rev()
                    .any(|p| p.get("tool_calls").is_some());
                assert!(has_parent, "고아 tool 메시지 발생 (index {})", i);
            }
        }
    }

    // P8-4: 최근 메시지만 남아도 예산 초과면 내용 절단으로 흡수.
    #[test]
    fn shrink_handles_huge_recent() {
        let mut c = vec![
            json!({ "role": "system", "content": "sys" }),
            msg("user", MAX_CONTEXT_CHARS),
            msg("assistant", MAX_CONTEXT_CHARS),
            msg("user", 10),
        ];
        trim_context(&mut c);
        let total: usize = c.iter().map(msg_len).sum();
        assert!(total <= MAX_CONTEXT_CHARS * 2, "절단 후에도 예산 초과: {}", total);
        // 마지막 사용자 발화는 보존
        assert_eq!(c.last().unwrap()["content"], "x".repeat(10));
    }

    // P10: 취소 플래그 set/clear/is_cancelled 왕복.
    #[test]
    fn cancel_flag_roundtrip() {
        let tab = "tab-test-cancel";
        clear_cancel(tab);
        assert!(!is_cancelled(tab));
        cancel_set().lock().unwrap().insert(tab.to_string());
        assert!(is_cancelled(tab));
        clear_cancel(tab);
        assert!(!is_cancelled(tab));
    }

    // P10: 다른 탭의 취소 플래그는 서로 간섭하지 않는다.
    #[test]
    fn cancel_is_per_tab() {
        clear_cancel("tab-A");
        clear_cancel("tab-B");
        cancel_set().lock().unwrap().insert("tab-A".to_string());
        assert!(is_cancelled("tab-A"));
        assert!(!is_cancelled("tab-B"), "탭 간 취소 플래그가 샜다");
        clear_cancel("tab-A");
        clear_cancel("tab-B");
    }

    // P7: data_dir 는 APPDATA 아래 TabMindRust 를 가리키고 실제로 생성된다.
    #[test]
    fn data_dir_is_created() {
        let d = data_dir();
        assert!(d.exists(), "data_dir 미생성: {:?}", d);
        let s = d.to_string_lossy().to_lowercase();
        assert!(s.contains("tabmindrust"), "경로에 앱 이름 없음: {}", s);
    }

    // P7: 마이그레이션 — 새 위치에 없고 예전 위치에 있으면 복사된다.
    #[test]
    fn migrate_copies_legacy_file() {
        let tmp = std::env::temp_dir().join(format!("tabmind_mig_{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp);
        let target = tmp.join("config.json");
        let _ = fs::remove_file(&target);
        // legacy_dirs() 는 app_dir()/cwd 를 본다 → cwd 에 임시 파일을 만들고 확인
        let cwd_file = std::env::current_dir().unwrap().join("mig_probe.json");
        fs::write(&cwd_file, "{\"probe\":true}").unwrap();
        let t2 = tmp.join("mig_probe.json");
        let _ = fs::remove_file(&t2);
        migrate_file(&t2);
        assert!(t2.exists(), "레거시 파일이 복사되지 않음");
        let body = fs::read_to_string(&t2).unwrap();
        assert!(body.contains("probe"));
        let _ = fs::remove_file(&cwd_file);
        let _ = fs::remove_file(&t2);
        let _ = fs::remove_dir_all(&tmp);
    }
}
