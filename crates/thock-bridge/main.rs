//! `thock-bridge`: the client a harness launches to reach a Thock vault
//! (spec `thock/specs/v55-agents-bridge.md` §12). `serve` is the stdio MCP
//! proxy; the other subcommands pair, connect a harness, mirror its memory
//! and report. Logging goes to stderr only; stdout is the MCP channel.

use chrono::Local;
use serde_json::{Value, json};
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;
use thock_bridge::{
    Cache, ClientConfig, DrainFailure, HARNESS_HEADER, HttpRequest, JsonRpcRequest,
    JsonRpcResponse, MirrorState, Outbox, OutboxEntry, PROTOCOL_HEADER, PROTOCOL_VERSION,
    PairRequest, PairResponse, error_response, offline_suffix, plan_mirror, sanitize_harness,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TIMEOUT: Duration = Duration::from_secs(8);
const SKILL_NAME: &str = "thock-memory";
const USAGE: &str = "thock-bridge — your other agents share the vault's memory

  thock-bridge pair <host:port> <code>          pair this machine with the desk
  thock-bridge serve [--harness <name>]         the stdio MCP server a harness launches
  thock-bridge connect <claude|codex|gemini> [--dry-run] [--yes] [--import]
                                                install the skill and register the server
  thock-bridge status                           desk reachability, cache age, outbox, mirror
  thock-bridge tagged <tag> [--since D] [--until D] [--limit N]
                                                lines tagged #tag in the vault, newest first
  thock-bridge mirror                           one mirror pass of the harness memory folders
  thock-bridge update [--yes]                   refresh the installed skill from the desk
";

/// Where the client keeps its config and state (§6.2). `THOCK_BRIDGE_HOME`
/// moves both, for tests and for a second identity on one machine.
struct Home {
    config_file: PathBuf,
    data_dir: PathBuf,
}

impl Home {
    fn resolve() -> Self {
        match std::env::var_os("THOCK_BRIDGE_HOME") {
            Some(home) => {
                let home = PathBuf::from(home);
                Self {
                    config_file: home.join("bridge.toml"),
                    data_dir: home.join("data"),
                }
            }
            None => Self {
                config_file: paths::config_dir().join("bridge.toml"),
                data_dir: paths::data_dir().join("bridge"),
            },
        }
    }

    fn cache(&self) -> Cache {
        Cache::open(self.data_dir.join("cache"))
    }

    fn outbox(&self) -> Outbox {
        Outbox::new(self.data_dir.join("outbox.jsonl"))
    }

    fn agents_dir(&self) -> PathBuf {
        self.data_dir.join("agents")
    }

    fn mirror_state_file(&self) -> PathBuf {
        self.data_dir.join("mirror-state.json")
    }

    /// What the desk refused for good, one line each, so `status` can show
    /// it after the moment has passed.
    fn refused_log(&self) -> PathBuf {
        self.data_dir.join("refused.log")
    }

    fn record_refusal(&self, what: &str, reason: &str) {
        let line = format!(
            "{} · {what} · {reason}\n",
            Local::now().format("%Y-%m-%d %H:%M")
        );
        if let Some(parent) = self.refused_log().parent()
            && std::fs::create_dir_all(parent).is_ok()
            && let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.refused_log())
        {
            file.write_all(line.as_bytes()).ok();
        }
    }

    fn refusals(&self) -> Vec<String> {
        std::fs::read_to_string(self.refused_log())
            .map(|raw| raw.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    fn load_config(&self) -> Option<ClientConfig> {
        let raw = std::fs::read_to_string(&self.config_file).ok()?;
        match ClientConfig::parse(&raw) {
            Ok(config) => Some(config),
            Err(error) => {
                eprintln!(
                    "thock-bridge: {} is not readable: {error}",
                    self.config_file.display()
                );
                None
            }
        }
    }

    /// The token file is private from its first byte.
    fn save_config(&self, config: &ClientConfig) -> Result<(), String> {
        if let Some(parent) = self.config_file.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options
            .open(&self.config_file)
            .map_err(|error| error.to_string())?;
        file.write_all(config.render().as_bytes())
            .map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // An existing file keeps its old mode through `open`; make sure.
            std::fs::set_permissions(&self.config_file, std::fs::Permissions::from_mode(0o600))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("pair") => pair(&args[1..]),
        Some("serve") => serve(&args[1..]),
        Some("connect") => connect(&args[1..]),
        Some("status") => status(),
        Some("tagged") => tagged(&args[1..]),
        Some("mirror") => mirror_command(),
        Some("update") => update(),
        Some("--version") | Some("-V") => {
            println!("thock-bridge {VERSION}");
            Ok(())
        }
        _ => {
            eprint!("{USAGE}");
            Err(String::new())
        }
    };
    if let Err(error) = code {
        if !error.is_empty() {
            eprintln!("thock-bridge: {error}");
        }
        std::process::exit(1);
    }
}

fn hostname() -> String {
    gethostname::gethostname()
        .to_string_lossy()
        .split('.')
        .next()
        .unwrap_or("this-machine")
        .to_string()
}

fn desk_url(desk: &str, path: &str) -> String {
    let desk = desk.trim().trim_end_matches('/');
    let desk = desk.strip_prefix("http://").unwrap_or(desk);
    format!("http://{desk}{path}")
}

/// A request to the desk with the paired token.
fn desk_request(
    config: &ClientConfig,
    method: &str,
    path: &str,
    body: Vec<u8>,
    extra: Vec<(String, String)>,
) -> HttpRequest {
    let mut headers = vec![
        (
            "Authorization".to_string(),
            format!("Bearer {}", config.token),
        ),
        ("Content-Type".to_string(), "application/json".to_string()),
        (PROTOCOL_HEADER.to_string(), PROTOCOL_VERSION.to_string()),
    ];
    headers.extend(extra);
    HttpRequest {
        method: method.to_string(),
        url: desk_url(&config.desk, path),
        headers,
        body,
    }
}

// --- pair ---

fn pair(args: &[String]) -> Result<(), String> {
    let [desk, code] = args else {
        return Err("usage: thock-bridge pair <host:port> <code>".into());
    };
    let home = Home::resolve();
    let body = serde_json::to_vec(&PairRequest {
        code: code.trim().to_string(),
        name: hostname(),
        version: VERSION.to_string(),
    })
    .map_err(|error| error.to_string())?;
    let response = thock_bridge::request(
        &HttpRequest {
            method: "POST".into(),
            url: desk_url(desk, "/v1/pair"),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body,
        },
        TIMEOUT,
    )?;
    if !response.is_success() {
        return Err(match response.status {
            410 => {
                "that code was already used or has expired; run Connect an agent on the desk again"
                    .into()
            }
            403 => "the desk refused the code; check it and try again".into(),
            other => format!("the desk answered {other}: {}", response.text().trim()),
        });
    }
    let paired: PairResponse = serde_json::from_slice(&response.body)
        .map_err(|error| format!("the desk's answer wasn't readable: {error}"))?;
    let config = ClientConfig {
        desk: desk.trim().trim_start_matches("http://").to_string(),
        token: paired.token,
        vault: paired.vault.clone(),
        client_name: hostname(),
        vault_folder: paired.vault_folder,
    };
    home.save_config(&config)?;
    println!(
        "Paired with {} on {}. Next: thock-bridge connect claude|codex|gemini",
        paired.vault, paired.desk
    );
    Ok(())
}

// --- serve ---

struct Proxy {
    home: Home,
    config: Option<ClientConfig>,
    cache: Cache,
    outbox: Outbox,
    harness: String,
    /// Set once the desk answers, cleared when it stops; drives the log
    /// lines so a flapping desk is visible without a line per call, and
    /// spares an offline call the outbox's own attempt first.
    online: Option<bool>,
    /// When the last mirror pass ran, so a tool call never waits on one
    /// that just happened.
    last_mirror: Option<std::time::Instant>,
}

/// How long after a mirror pass the next write may trigger another.
const MIRROR_INTERVAL: Duration = Duration::from_secs(60);

/// Why a forwarded call did not come back as a JSON-RPC reply.
enum ForwardFailure {
    /// No usable answer: the desk is away, or broke.
    Transport(String),
    /// The desk answered a plain refusal (a 4xx without JSON-RPC in it).
    Refused(u16, String),
}

impl Proxy {
    /// Whether this is the desk's own computer.
    fn is_local(&self) -> bool {
        self.config
            .as_ref()
            .is_some_and(|config| !config.vault_folder.is_empty())
    }

    fn desk_label(&self) -> String {
        self.config
            .as_ref()
            .map(|config| config.desk.clone())
            .unwrap_or_else(|| "(not paired)".into())
    }

    fn note_online(&mut self, online: bool) {
        if self.online != Some(online) {
            eprintln!(
                "thock-bridge: the desk at {} is {}",
                self.desk_label(),
                if online {
                    "reachable"
                } else {
                    "unreachable; answering from cache"
                }
            );
            self.online = Some(online);
        }
    }

    fn harness_header(&self, harness: &str) -> Vec<(String, String)> {
        let harness = if harness.is_empty() {
            self.harness.as_str()
        } else {
            harness
        };
        vec![(HARNESS_HEADER.to_string(), harness.to_string())]
    }

    /// Forwards one request to the desk under `harness`'s name.
    fn forward(
        &self,
        request: &JsonRpcRequest,
        harness: &str,
    ) -> Result<JsonRpcResponse, ForwardFailure> {
        let config = self.config.as_ref().ok_or_else(|| {
            ForwardFailure::Transport(
                "not paired with a desk yet; run `thock-bridge pair <host:port> <code>`".into(),
            )
        })?;
        let body = serde_json::to_vec(request)
            .map_err(|error| ForwardFailure::Transport(error.to_string()))?;
        let http = desk_request(config, "POST", "/mcp", body, self.harness_header(harness));
        let response = thock_bridge::request(&http, TIMEOUT).map_err(ForwardFailure::Transport)?;
        if response.status >= 500 {
            return Err(ForwardFailure::Transport(format!(
                "the desk answered {}",
                response.status
            )));
        }
        if response.status == 401 {
            return Ok(error_response(
                request.id.clone().unwrap_or(Value::Null),
                -32001,
                "the desk no longer knows this machine; pair again from the desk",
            ));
        }
        if response.status == 202 {
            return Err(ForwardFailure::Transport(
                "the desk accepted a notification without a reply".into(),
            ));
        }
        if matches!(response.status, 408 | 429) {
            return Err(ForwardFailure::Transport(format!(
                "the desk answered {}; try again",
                response.status
            )));
        }
        let text = response.text();
        match JsonRpcResponse::parse(&text) {
            Ok(parsed) => Ok(parsed),
            Err(_) if response.status >= 400 => {
                let reason = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|value| value.get("error")?.as_str().map(str::to_string))
                    .unwrap_or_else(|| text.trim().to_string());
                Err(ForwardFailure::Refused(response.status, reason))
            }
            Err(error) => Err(ForwardFailure::Transport(format!(
                "the desk's answer wasn't readable: {error}"
            ))),
        }
    }

    fn drain_outbox(&mut self) {
        if self.outbox.is_empty() || self.config.is_none() || self.online == Some(false) {
            return;
        }
        let outbox = self.outbox.clone();
        let report = outbox.drain(|entry| {
            let request = JsonRpcRequest::new(
                json!(format!("outbox-{}", entry.id)),
                "tools/call",
                json!({"name": entry.tool, "arguments": entry.args}),
            )
            .with_meta(&thock_bridge::CallMeta {
                call_id: Some(entry.id.clone()),
                date: entry.date(),
            });
            let response = match self.forward(&request, &entry.harness) {
                Ok(response) => response,
                Err(ForwardFailure::Transport(reason)) => {
                    return Err(DrainFailure::Transport(reason));
                }
                Err(ForwardFailure::Refused(status, reason)) => {
                    return Err(DrainFailure::Refused(format!("{status}: {reason}")));
                }
            };
            if let Some(error) = response.error {
                // -32602 and -32601 are permanent: the arguments or the tool
                // are wrong. -32001 (unknown client) is worth retrying once
                // the machine pairs again.
                return Err(if matches!(error.code, -32602 | -32601) {
                    DrainFailure::Refused(error.message)
                } else {
                    DrainFailure::Transport(error.message)
                });
            }
            // Only a refusal the desk marked as such is final; an unmarked
            // error (its disk, a lock) is tried again next time (R3).
            match response.tool_result() {
                Some(result) if result.is_refusal() => {
                    Err(DrainFailure::Refused(result.first_text().to_string()))
                }
                Some(result) if result.is_error => {
                    Err(DrainFailure::Transport(result.first_text().to_string()))
                }
                _ => Ok(()),
            }
        });
        if report.sent > 0 {
            eprintln!(
                "thock-bridge: {} queued line(s) landed on the desk",
                report.sent
            );
            self.note_online(true);
        }
        for (entry, reason) in &report.refused {
            let what = format!("{} {}", entry.tool, entry.args);
            eprintln!(
                "thock-bridge: the desk refused a queued {}: {reason}",
                entry.tool
            );
            self.home.record_refusal(&what, reason);
        }
        if let Some(stop) = report.stopped {
            eprintln!(
                "thock-bridge: a queued {} is still waiting: {}",
                stop.entry.tool, stop.reason
            );
        }
    }

    /// A pass now, or nothing when one ran a moment ago: a tool call must
    /// not pay for the mirror.
    fn mirror_if_due(&mut self) {
        let due = self
            .last_mirror
            .is_none_or(|last| last.elapsed() >= MIRROR_INTERVAL);
        if due {
            self.mirror();
        }
    }

    fn mirror(&mut self) {
        self.last_mirror = Some(std::time::Instant::now());
        if let Some(config) = &self.config {
            match mirror_pass(&self.home, config, false) {
                Ok(report) => {
                    if report.uploaded > 0 {
                        eprintln!("thock-bridge: mirrored {} file(s)", report.uploaded);
                    }
                    for (path, reason) in report.refused {
                        eprintln!("thock-bridge: the desk refused {path}: {reason}");
                    }
                }
                Err(error) => eprintln!("thock-bridge: mirror skipped: {error}"),
            }
        }
    }

    fn handle(&mut self, request: JsonRpcRequest) -> Option<JsonRpcResponse> {
        if request.method == "initialize"
            && self.harness == "agent"
            && let Some(name) = request
                .params
                .as_ref()
                .and_then(|params| params.get("clientInfo"))
                .and_then(|info| info.get("name"))
                .and_then(Value::as_str)
        {
            self.harness = sanitize_harness(name);
        }
        let id = request.id.clone()?;
        match request.method.as_str() {
            "initialize" | "ping" | "tools/list" | "resources/list" => {
                local_answer(request, VERSION)
            }
            "tools/call" | "resources/read" => {
                // Known to be offline: the call goes straight to the cache
                // instead of paying for the outbox's own attempt first.
                self.drain_outbox();
                let tool = request.tool_name().map(str::to_string);
                let arguments = request.arguments();
                let is_write = matches!(tool.as_deref(), Some("remember" | "note_today"));
                // Only a queued line carries a date (the day it was queued,
                // set on the drain); a live call is today by the desk's own
                // clock, which may differ from this machine's.
                let request = if is_write {
                    request.with_meta(&thock_bridge::CallMeta {
                        call_id: Some(uuid::Uuid::new_v4().to_string()),
                        date: None,
                    })
                } else {
                    request
                };
                let harness = self.harness.clone();
                match self.forward(&request, &harness) {
                    Ok(response) => {
                        let was_offline = self.online == Some(false);
                        self.note_online(true);
                        if was_offline {
                            // The desk is back: what queued while it was
                            // away goes now, after the call that found out.
                            self.drain_outbox();
                        }
                        self.remember_answer(&request, tool.as_deref(), &arguments, &response);
                        if is_write {
                            self.mirror_if_due();
                        }
                        Some(response)
                    }
                    Err(ForwardFailure::Refused(status, reason)) => {
                        self.note_online(true);
                        Some(thock_bridge::result_response(
                            id,
                            json!(thock_bridge::CallToolResponse::error(format!(
                                "the desk refused it ({status}): {reason}"
                            ))),
                        ))
                    }
                    Err(ForwardFailure::Transport(reason)) => {
                        self.note_online(false);
                        Some(self.offline_answer(
                            id,
                            &request,
                            tool.as_deref(),
                            &arguments,
                            &reason,
                        ))
                    }
                }
            }
            other => Some(error_response(
                id,
                thock_bridge::METHOD_NOT_FOUND,
                &format!("{other} is not served here"),
            )),
        }
    }

    /// Keeps what the desk said, so the next outage can answer (§9.4).
    fn remember_answer(
        &self,
        request: &JsonRpcRequest,
        tool: Option<&str>,
        arguments: &Value,
        response: &JsonRpcResponse,
    ) {
        if request.method == "resources/read" {
            let uri = request
                .params
                .as_ref()
                .and_then(|params| params.get("uri"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let text = response
                .result
                .as_ref()
                .and_then(|result| result.get("contents"))
                .and_then(|contents| contents.get(0))
                .and_then(|first| first.get("text"))
                .and_then(Value::as_str);
            if let Some(text) = text {
                let stored = if uri == thock_bridge::INDEX_RESOURCE_URI {
                    self.cache.store_index(text)
                } else if let Some(path) = uri.strip_prefix(thock_bridge::NOTE_RESOURCE_PREFIX) {
                    self.cache.store_note(path, text)
                } else {
                    Ok(())
                };
                if let Err(error) = stored {
                    eprintln!("thock-bridge: couldn't cache {uri}: {error}");
                }
            }
            return;
        }
        let Some(result) = response.tool_result() else {
            return;
        };
        if result.is_error {
            return;
        }
        let text = result.first_text();
        let stored = match tool {
            Some("context") => self.cache.store_context(text),
            Some("read") => match arguments.get("path").and_then(Value::as_str) {
                Some(path) => self.cache.store_note(path.trim(), text),
                None => Ok(()),
            },
            Some("search") => match search_key(arguments) {
                // Unwalled hits are not kept outside the vault.
                Some(_) if self.is_local() => Ok(()),
                Some(key) => self.cache.store_search(&key, text),
                None => Ok(()),
            },
            _ => Ok(()),
        };
        if let Err(error) = stored {
            eprintln!("thock-bridge: couldn't write the cache: {error}");
        }
    }

    /// The desk is away: reads come from the cache, marked as such; writes
    /// queue; the rest says what is missing and names the desk (G3, G7).
    fn offline_answer(
        &self,
        id: Value,
        request: &JsonRpcRequest,
        tool: Option<&str>,
        arguments: &Value,
        reason: &str,
    ) -> JsonRpcResponse {
        let desk = self.desk_label();
        let from_cache = |cached: Option<thock_bridge::CachedText>, what: &str| match cached {
            Some(cached) => thock_bridge::CallToolResponse::text(format!(
                "{}{}",
                cached.text,
                offline_suffix(&cached.as_of, &desk)
            )),
            None => thock_bridge::CallToolResponse::error(format!(
                "{what} isn't in the cache and the desk at {desk} is unreachable ({reason})"
            )),
        };
        if request.method == "resources/read" {
            let uri = request
                .params
                .as_ref()
                .and_then(|params| params.get("uri"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if let Some(path) = uri.strip_prefix(thock_bridge::NOTE_RESOURCE_PREFIX)
                && thock_bridge::HealthWall::hides_path(path)
            {
                return error_response(
                    id,
                    thock_bridge::INVALID_PARAMS,
                    &format!("{path} is not in the vault"),
                );
            }
            let cached = if uri == thock_bridge::INDEX_RESOURCE_URI {
                self.cache.index()
            } else {
                uri.strip_prefix(thock_bridge::NOTE_RESOURCE_PREFIX)
                    .and_then(|path| self.cache.note(path))
            };
            return match cached {
                Some(cached) => thock_bridge::result_response(
                    id,
                    json!({"contents": [{"uri": uri, "mimeType": "text/markdown", "text": format!("{}{}", cached.text, offline_suffix(&cached.as_of, &desk))}]}),
                ),
                None => error_response(
                    id,
                    thock_bridge::INVALID_PARAMS,
                    &format!("{uri} isn't in the cache and the desk at {desk} is unreachable"),
                ),
            };
        }
        let answer = match tool {
            Some("context") => from_cache(self.cache.context(), "the vault's context"),
            Some("read") => match arguments.get("path").and_then(Value::as_str) {
                // Behind the wall a note answers as a missing one would.
                Some(path) if thock_bridge::HealthWall::hides_path(path) => {
                    thock_bridge::CallToolResponse::refused(format!(
                        "{} is not in the vault",
                        path.trim()
                    ))
                }
                Some(path) => from_cache(self.cache.note(path.trim()), path.trim()),
                None => thock_bridge::CallToolResponse::error(format!(
                    "a note can only be found by title when the desk at {desk} is reachable"
                )),
            },
            Some("search") => from_cache(
                search_key(arguments).and_then(|key| self.cache.search(&key)),
                "that search",
            ),
            Some("recent") => thock_bridge::CallToolResponse::error(format!(
                "recent needs the desk, and the desk at {desk} is unreachable ({reason})"
            )),
            Some("tagged") => {
                match thock_bridge::validate_tool_arguments("tagged", arguments, !self.is_local()) {
                    Err(refusal) => thock_bridge::CallToolResponse::refused(refusal.message()),
                    Ok(()) => thock_bridge::CallToolResponse::error(format!(
                        "tagged needs the desk, and the desk at {desk} is unreachable ({reason})"
                    )),
                }
            }
            Some(name @ ("remember" | "note_today")) => {
                // A line the desk would refuse anyway never enters the queue,
                // so one bad call can't hold the rest back (M3).
                if let Err(refusal) =
                    thock_bridge::validate_tool_arguments(name, arguments, !self.is_local())
                {
                    return thock_bridge::result_response(
                        id,
                        json!(thock_bridge::CallToolResponse::refused(refusal.message())),
                    );
                }
                let entry = OutboxEntry::new(name, arguments.clone(), &self.harness);
                match self.outbox.push(&entry) {
                    Ok(()) => thock_bridge::CallToolResponse::text(thock_bridge::QUEUED_SENTENCE),
                    Err(error) => thock_bridge::CallToolResponse::error(format!(
                        "the desk at {desk} is unreachable and the line couldn't be queued: {error}"
                    )),
                }
            }
            Some(other) => thock_bridge::CallToolResponse::error(format!("no tool named {other}")),
            None => {
                return error_response(
                    id,
                    thock_bridge::INVALID_PARAMS,
                    "tools/call needs a tool name",
                );
            }
        };
        thock_bridge::result_response(id, json!(answer))
    }
}

/// `initialize`, `ping` and the lists need no desk.
fn local_answer(request: JsonRpcRequest, version: &str) -> Option<JsonRpcResponse> {
    let id = request.id.clone()?;
    Some(match request.method.as_str() {
        "initialize" => thock_bridge::result_response(id, thock_bridge::initialize_result(version)),
        "ping" => thock_bridge::result_response(id, json!({})),
        "tools/list" => thock_bridge::result_response(id, json!({"tools": thock_bridge::tools()})),
        "resources/list" => {
            thock_bridge::result_response(id, json!({"resources": thock_bridge::resources()}))
        }
        other => error_response(
            id,
            thock_bridge::METHOD_NOT_FOUND,
            &format!("{other} is not served here"),
        ),
    })
}

fn search_key(arguments: &Value) -> Option<String> {
    let query = arguments.get("query")?.as_str()?.trim().to_string();
    if query.is_empty() {
        return None;
    }
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map(|limit| usize::try_from(limit).unwrap_or(50))
        .unwrap_or(10)
        .clamp(1, 50);
    let since = arguments
        .get("since")
        .and_then(Value::as_str)
        .and_then(|since| chrono::NaiveDate::parse_from_str(since.trim(), "%Y-%m-%d").ok());
    let folder = arguments
        .get("folder")
        .and_then(Value::as_str)
        .map(|folder| folder.trim().trim_matches('/').to_string())
        .filter(|folder| !folder.is_empty());
    Some(
        thock_bridge::SearchQuery {
            query,
            limit,
            since,
            folder,
        }
        .cache_key(),
    )
}

fn serve(args: &[String]) -> Result<(), String> {
    let mut harness = "agent".to_string();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--harness" => {
                harness = sanitize_harness(args.get(index + 1).map(String::as_str).unwrap_or(""));
                index += 2;
            }
            other => return Err(format!("unknown option {other}\n{USAGE}")),
        }
    }
    let home = Home::resolve();
    let config = home.load_config();
    if config.is_none() {
        eprintln!(
            "thock-bridge: not paired yet; tools will answer so until `thock-bridge pair` runs"
        );
    }
    let mut proxy = Proxy {
        cache: home.cache(),
        outbox: home.outbox(),
        home,
        config,
        harness,
        online: None,
        last_mirror: None,
    };
    proxy.drain_outbox();
    proxy.mirror();

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut line = String::new();
    loop {
        line.clear();
        let read = stdin
            .lock()
            .read_line(&mut line)
            .map_err(|error| format!("stdin closed badly: {error}"))?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match JsonRpcRequest::parse(trimmed) {
            Ok(request) => proxy.handle(request),
            Err(error) => Some(*error),
        };
        if let Some(response) = response {
            let mut out = stdout.lock();
            writeln!(out, "{}", response.to_json())
                .and_then(|()| out.flush())
                .map_err(|error| format!("stdout closed: {error}"))?;
        }
    }
    proxy.mirror();
    Ok(())
}

// --- mirror ---

struct MirrorReport {
    uploaded: usize,
    /// `harness/path` the desk refused, with its reason; never silent.
    refused: Vec<(String, String)>,
}

/// Uploads every harness folder's newer files (§9.6). A file the desk
/// refuses (a 4xx) is skipped and reported once, and tried again only when
/// it changes; only a desk that does not answer stops the pass.
fn mirror_pass(home: &Home, config: &ClientConfig, verbose: bool) -> Result<MirrorReport, String> {
    let agents_dir = home.agents_dir();
    let mut report = MirrorReport {
        uploaded: 0,
        refused: Vec::new(),
    };
    let Ok(harnesses) = std::fs::read_dir(&agents_dir) else {
        return Ok(report);
    };
    let state_file = home.mirror_state_file();
    let mut state = MirrorState::load(&state_file);
    for harness in harnesses.flatten() {
        let Some(name) = harness.file_name().to_str().map(sanitize_harness) else {
            continue;
        };
        if !harness.path().is_dir() {
            continue;
        }
        let prefix = format!("{name}/");
        let scoped = MirrorState {
            uploaded: state
                .uploaded
                .iter()
                .filter_map(|(key, value)| {
                    key.strip_prefix(&prefix)
                        .map(|rest| (rest.to_string(), *value))
                })
                .collect(),
            refused: state
                .refused
                .iter()
                .filter_map(|(key, value)| {
                    key.strip_prefix(&prefix)
                        .map(|rest| (rest.to_string(), value.clone()))
                })
                .collect(),
        };
        for file in plan_mirror(&harness.path(), &scoped) {
            let bytes = std::fs::read(&file.absolute).map_err(|error| error.to_string())?;
            let path = file
                .relative
                .split('/')
                .map(thock_bridge::percent_encode)
                .collect::<Vec<_>>()
                .join("/");
            let request = desk_request(
                config,
                "PUT",
                &format!("/v1/agents/{}/{path}", thock_bridge::percent_encode(&name)),
                bytes,
                vec![("Content-Type".into(), "application/octet-stream".into())],
            );
            let response = thock_bridge::request(&request, TIMEOUT)?;
            let label = format!("{name}/{}", file.relative);
            if response.status >= 500 {
                return Err(format!("the desk answered {} for {label}", response.status));
            }
            if !response.is_success() {
                let reason = serde_json::from_slice::<Value>(&response.body)
                    .ok()
                    .and_then(|value| value.get("error")?.as_str().map(str::to_string))
                    .unwrap_or_else(|| response.text().trim().to_string());
                let reason = format!("{}: {reason}", response.status);
                state.record_refusal(&label, file.modified_secs, file.size, &reason);
                state.save(&state_file).map_err(|error| error.to_string())?;
                home.record_refusal(&label, &reason);
                if verbose {
                    println!("refused {label}: {reason}");
                }
                report.refused.push((label, reason));
                continue;
            }
            state.record(&label, file.modified_secs);
            state.save(&state_file).map_err(|error| error.to_string())?;
            report.uploaded += 1;
            if verbose {
                println!("mirrored {label}");
            }
        }
    }
    Ok(report)
}

fn mirror_command() -> Result<(), String> {
    let home = Home::resolve();
    let config = home
        .load_config()
        .ok_or("not paired; run `thock-bridge pair` first")?;
    let report = mirror_pass(&home, &config, true)?;
    println!(
        "{} file(s) mirrored into {}'s memory/agents/{}",
        report.uploaded,
        config.vault,
        if report.refused.is_empty() {
            String::new()
        } else {
            format!("; {} refused (see above)", report.refused.len())
        }
    );
    Ok(())
}

// --- status ---

fn status() -> Result<(), String> {
    let home = Home::resolve();
    let Some(config) = home.load_config() else {
        println!(
            "Not paired. Run `thock-bridge pair <host:port> <code>` with the code from Connect an agent on the desk."
        );
        return Ok(());
    };
    println!("Desk: {} (vault {})", config.desk, config.vault);
    let health = thock_bridge::request(
        &desk_request(&config, "GET", "/v1/health", Vec::new(), Vec::new()),
        Duration::from_secs(3),
    );
    match health {
        Ok(response) if response.is_success() => {
            let body: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
            println!(
                "Reachable: yes (Thock {} on {}, serving since {})",
                body["version"].as_str().unwrap_or("?"),
                body["desk"].as_str().unwrap_or("?"),
                body["serving_since"].as_str().unwrap_or("?")
            );
        }
        Ok(response) if response.status == 401 => {
            println!("Reachable: yes, but the desk no longer knows this machine; pair again");
        }
        Ok(response) => println!("Reachable: answered {}", response.status),
        Err(error) => println!("Reachable: no ({error})"),
    }
    match home.cache().age() {
        Some(age) => println!("Cache: context as of {age}"),
        None => println!("Cache: empty"),
    }
    let outbox = home.outbox();
    println!("Outbox: {} queued line(s)", outbox.len());
    let refusals = home.refusals();
    match refusals.last() {
        Some(last) => println!(
            "Refused by the desk: {} line(s), last: {last}",
            refusals.len()
        ),
        None => println!("Refused by the desk: none"),
    }
    let state = MirrorState::load(&home.mirror_state_file());
    println!(
        "Mirror: {} file(s) recorded from {}",
        state.uploaded.len(),
        home.agents_dir().display()
    );
    Ok(())
}

// --- tagged ---

/// The harness a one-shot command calls as, for the desk's records.
const CLI_HARNESS: &str = "terminal";

/// `thock-bridge tagged`: the `tagged` tool from a shell, through the same
/// `/mcp` endpoint and the same refusals as an agent's call (V59 §5.4).
fn tagged(args: &[String]) -> Result<(), String> {
    let arguments = tagged_arguments(args)?;
    let home = Home::resolve();
    let config = home.load_config().ok_or(
        "not paired with a desk yet; run `thock-bridge pair <host:port> <code>`".to_string(),
    )?;
    let request = JsonRpcRequest::new(
        json!(1),
        "tools/call",
        json!({"name": "tagged", "arguments": arguments}),
    );
    let body = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
    let http = desk_request(
        &config,
        "POST",
        "/mcp",
        body,
        vec![(HARNESS_HEADER.to_string(), CLI_HARNESS.to_string())],
    );
    let response = thock_bridge::request(&http, TIMEOUT)
        .map_err(|error| format!("the desk at {} is unreachable ({error})", config.desk))?;
    if response.status == 401 {
        return Err("the desk no longer knows this machine; pair again from the desk".into());
    }
    if !response.is_success() {
        return Err(format!("the desk answered {}", response.status));
    }
    let response = JsonRpcResponse::parse(&response.text())
        .map_err(|error| format!("the desk's answer wasn't readable: {error}"))?;
    if let Some(error) = response.error {
        return Err(error.message);
    }
    let result = response
        .tool_result()
        .ok_or("the desk's answer held no tool result".to_string())?;
    if result.is_error {
        return Err(result.first_text().to_string());
    }
    println!("{}", result.first_text());
    Ok(())
}

/// `<tag> [--since D] [--until D] [--limit N]` as the tool's arguments.
fn tagged_arguments(args: &[String]) -> Result<Value, String> {
    let mut arguments = serde_json::Map::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "--since" | "--until" | "--limit" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| format!("{arg} needs a value\n{USAGE}"))?;
                let value = if arg == "--limit" {
                    json!(
                        value
                            .parse::<u64>()
                            .map_err(|_| format!("--limit needs a number, not {value}"))?
                    )
                } else {
                    json!(value)
                };
                arguments.insert(arg.trim_start_matches('-').to_string(), value);
                index += 2;
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown option {other}\n{USAGE}"));
            }
            tag => {
                if arguments.contains_key("tag") {
                    return Err("one tag at a time".into());
                }
                arguments.insert("tag".into(), json!(tag));
                index += 1;
            }
        }
    }
    if !arguments.contains_key("tag") {
        return Err(format!("tagged needs a tag\n{USAGE}"));
    }
    Ok(Value::Object(arguments))
}

// --- connect / update ---

struct Harness {
    id: &'static str,
    skills_dir: &'static str,
    label: &'static str,
}

fn harness_for(name: &str) -> Option<Harness> {
    Some(match name {
        "claude" | "claude-code" => Harness {
            id: "claude-code",
            skills_dir: ".claude/skills",
            label: "Claude Code",
        },
        "codex" => Harness {
            id: "codex",
            skills_dir: ".codex/skills",
            label: "Codex",
        },
        "gemini" => Harness {
            id: "gemini",
            skills_dir: ".gemini/skills",
            label: "Gemini CLI",
        },
        _ => return None,
    })
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths::home_dir().clone())
}

fn canonical_skill_file() -> PathBuf {
    home_dir()
        .join(".agents/skills")
        .join(SKILL_NAME)
        .join("SKILL.md")
}

/// What the person sees before a fetched skill is written over the
/// installed one: its SHA-256 and a short line-level diff. The channel is
/// plain HTTP, so the file is shown, not trusted silently.
fn skill_report(installed: &Path, fetched: &str) -> String {
    let mut report = format!("SHA-256 {}", thock_bridge::sha256_hex(fetched));
    let current = std::fs::read_to_string(installed).unwrap_or_default();
    if current == fetched {
        report.push_str("\n  (identical to the installed file)");
        return report;
    }
    if current.is_empty() {
        report.push_str(&format!("\n  new file, {} lines", fetched.lines().count()));
        return report;
    }
    let old_lines: Vec<&str> = current.lines().collect();
    let new_lines: Vec<&str> = fetched.lines().collect();
    let removed: Vec<&str> = old_lines
        .iter()
        .filter(|line| !new_lines.contains(line))
        .copied()
        .collect();
    let added: Vec<&str> = new_lines
        .iter()
        .filter(|line| !old_lines.contains(line))
        .copied()
        .collect();
    report.push_str(&format!(
        "\n  {} line(s) added, {} removed against the installed file",
        added.len(),
        removed.len()
    ));
    for line in removed.iter().take(6) {
        report.push_str(&format!("\n  - {line}"));
    }
    for line in added.iter().take(6) {
        report.push_str(&format!("\n  + {line}"));
    }
    if removed.len() > 6 || added.len() > 6 {
        report.push_str("\n  …");
    }
    report
}

fn fetch_skill(config: &ClientConfig) -> Result<String, String> {
    let response = thock_bridge::request(
        &desk_request(config, "GET", "/v1/skill", Vec::new(), Vec::new()),
        TIMEOUT,
    )?;
    if !response.is_success() {
        return Err(format!(
            "the desk answered {} for the skill; is the Agents Routine still installed?",
            response.status
        ));
    }
    Ok(response.text())
}

/// The plan `connect` prints before touching anything.
struct Step {
    describe: String,
    /// Said before the question, when the step changes something the
    /// person would want to know about first.
    warning: Option<String>,
    apply: Box<dyn FnOnce() -> Result<(), String>>,
}

fn confirm(prompt: &str, yes: bool) -> Result<bool, String> {
    if yes {
        return Ok(true);
    }
    eprint!("{prompt} [y/N] ");
    let mut answer = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(|error| error.to_string())?;
    Ok(answer.trim().eq_ignore_ascii_case("y"))
}

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(path, text).map_err(|error| error.to_string())
}

fn link_skill(target_dir: &Path) -> Result<(), String> {
    let link = target_dir.join(SKILL_NAME);
    let canonical = canonical_skill_file()
        .parent()
        .map(Path::to_path_buf)
        .ok_or("no skill folder")?;
    if link.symlink_metadata().is_ok() {
        return Ok(());
    }
    std::fs::create_dir_all(target_dir).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&canonical, &link).map_err(|error| error.to_string())
    }
    #[cfg(not(unix))]
    {
        let _ = canonical;
        Err("symlinks are not supported here; copy the skill folder by hand".into())
    }
}

/// How the agents on the vault's own computer are told where it is (V65 §9.7).
const VAULT_VARIABLE: &str = "THOCK_VAULT";

/// `vault_folder` is empty on another computer than the vault's.
fn mcp_add_command(harness: &Harness, binary: &str, vault_folder: &str) -> Vec<String> {
    let variable = |flag: &str| {
        if vault_folder.is_empty() {
            Vec::new()
        } else {
            vec![flag.to_string(), format!("{VAULT_VARIABLE}={vault_folder}")]
        }
    };
    let words =
        |words: &[&str]| -> Vec<String> { words.iter().map(|word| word.to_string()).collect() };
    let serve = words(&[binary, "serve", "--harness", harness.id]);
    match harness.id {
        // Its `--env` takes every word up to the next flag.
        "claude-code" => [
            words(&["claude", "mcp", "add", "--scope", "user"]),
            variable("--env"),
            words(&["--transport", "stdio", "thock", "--"]),
            serve,
        ]
        .concat(),
        "codex" => [
            words(&["codex", "mcp", "add", "thock"]),
            variable("--env"),
            words(&["--"]),
            serve,
        ]
        .concat(),
        _ => [
            words(&["gemini", "mcp", "add", "-s", "user"]),
            variable("-e"),
            words(&["thock"]),
            serve,
        ]
        .concat(),
    }
}

/// What to add by hand when the CLI's own command isn't available.
fn manual_block(harness: &Harness, binary: &str, vault_folder: &str) -> String {
    let mut server = json!({"command": binary, "args": ["serve", "--harness", harness.id]});
    if !vault_folder.is_empty() {
        server["env"] = json!({VAULT_VARIABLE: vault_folder});
    }
    let json_block = |server: Value| {
        serde_json::to_string_pretty(&json!({"mcpServers": {"thock": server}})).unwrap_or_default()
    };
    match harness.id {
        "claude-code" => {
            server["type"] = json!("stdio");
            format!("~/.claude.json (user scope):\n{}", json_block(server))
        }
        "codex" => {
            let mut block = format!(
                "~/.codex/config.toml:\n[mcp_servers.thock]\ncommand = \"{binary}\"\nargs = [\"serve\", \"--harness\", \"codex\"]\n"
            );
            if !vault_folder.is_empty() {
                let folder = toml::Value::String(vault_folder.to_string());
                block.push_str(&format!("env = {{ {VAULT_VARIABLE} = {folder} }}\n"));
            }
            block
        }
        _ => format!("~/.gemini/settings.json:\n{}", json_block(server)),
    }
}

/// Claude Code's per-project memory folders, as `connect --import` finds
/// them: `(project slug, memory dir)`.
fn claude_project_memories() -> Vec<(String, PathBuf)> {
    let projects = home_dir().join(".claude/projects");
    let Ok(entries) = std::fs::read_dir(&projects) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let memory = entry.path().join("memory");
            let has_files = std::fs::read_dir(&memory)
                .ok()?
                .flatten()
                .any(|file| file.path().is_file());
            has_files.then(|| (entry.file_name().to_string_lossy().into_owned(), memory))
        })
        .collect();
    found.sort();
    found
}

/// Copies each project's existing memory files into the mirror folder under
/// `imported/<project-slug>/`, so what Claude already learned reaches the
/// vault for Reflect and search while its new flat `MEMORY.md` starts empty.
fn import_claude_memories(mirror_dir: &Path) -> Result<usize, String> {
    let mut copied = 0;
    for (slug, memory) in claude_project_memories() {
        let destination = mirror_dir.join("imported").join(&slug);
        std::fs::create_dir_all(&destination).map_err(|error| error.to_string())?;
        for entry in std::fs::read_dir(&memory)
            .map_err(|error| error.to_string())?
            .flatten()
        {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name() else {
                continue;
            };
            std::fs::copy(&path, destination.join(name)).map_err(|error| error.to_string())?;
            copied += 1;
        }
    }
    Ok(copied)
}

// Running the CLI's own `mcp add` and waiting on it is the point: this binary
// has no runtime and the person is watching.
#[allow(clippy::disallowed_methods)]
fn connect(args: &[String]) -> Result<(), String> {
    let mut dry_run = false;
    let mut yes = false;
    let mut import = false;
    let mut name = None;
    for arg in args {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "--yes" | "-y" => yes = true,
            "--import" => import = true,
            other if name.is_none() => name = Some(other.to_string()),
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    let name = name.ok_or(
        "usage: thock-bridge connect <claude|codex|gemini> [--dry-run] [--yes] [--import]",
    )?;
    let harness = harness_for(&name).ok_or_else(|| {
        format!(
            "{name} isn't a harness this command knows; the skill and the server work from any MCP client, see the printed config block"
        )
    })?;
    let home = Home::resolve();
    let config = home
        .load_config()
        .ok_or("not paired; run `thock-bridge pair` first")?;
    let claude_settings = home_dir().join(".claude/settings.json");
    // Read before anything is done, so that a file that can't be stops it all.
    let current = match harness.id {
        "claude-code" => read_settings(&claude_settings)?,
        _ => serde_json::Map::new(),
    };
    let skill = fetch_skill(&config)?;
    let binary = std::env::current_exe()
        .ok()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "thock-bridge".to_string());

    let mut steps: Vec<Step> = Vec::new();
    let canonical = canonical_skill_file();
    steps.push(Step {
        describe: format!("write {}", canonical.display()),
        warning: Some(skill_report(&canonical, &skill)),
        apply: Box::new({
            let canonical = canonical.clone();
            move || write_text(&canonical, &skill)
        }),
    });
    let skills_dir = home_dir().join(harness.skills_dir);
    steps.push(Step {
        describe: format!(
            "link {} -> {}",
            skills_dir.join(SKILL_NAME).display(),
            canonical
                .parent()
                .map(Path::display)
                .map(|p| p.to_string())
                .unwrap_or_default()
        ),
        warning: None,
        apply: Box::new(move || link_skill(&skills_dir)),
    });
    let command = mcp_add_command(&harness, &binary, &config.vault_folder);
    let block = manual_block(&harness, &binary, &config.vault_folder);
    steps.push(Step {
        describe: format!("run `{}`", command.join(" ")),
        warning: None,
        apply: Box::new(move || {
            let status = std::process::Command::new(&command[0])
                .args(&command[1..])
                .status();
            match status {
                Ok(status) if status.success() => Ok(()),
                Ok(status) => {
                    eprintln!(
                        "the command exited with {status}; add this by hand instead:\n{block}"
                    );
                    Ok(())
                }
                Err(error) => {
                    eprintln!(
                        "couldn't run {}: {error}; add this by hand instead:\n{block}",
                        command[0]
                    );
                    Ok(())
                }
            }
        }),
    });
    let mirror_dir = home.agents_dir().join(harness.id);
    if harness.id == "claude-code" && !config.vault_folder.is_empty() {
        let settings = claude_settings.clone();
        let folder = config.vault_folder.clone();
        let variable = current.get("env").and_then(|env| env.get(VAULT_VARIABLE));
        steps.push(Step {
            describe: format!("set {VAULT_VARIABLE} = {folder} in {}", settings.display()),
            // The server's own environment doesn't reach the agent's shell.
            warning: replaces(VAULT_VARIABLE, variable, &folder),
            apply: Box::new(move || set_vault_variable(&settings, &folder)),
        });
    }
    if harness.id == "claude-code" {
        let projects = claude_project_memories();
        let mut warning = format!(
            "This points Claude Code's auto memory for EVERY project at one folder. {} \
             Pass --import to copy them into the mirror first (under imported/), where \
             Reflect and search can still reach them.",
            match projects.len() {
                0 => "No per-project memory exists under ~/.claude/projects yet.".to_string(),
                1 => format!(
                    "The existing memory of 1 project ({}) stops loading in Claude Code.",
                    projects[0].0
                ),
                n => format!(
                    "The existing memories of {n} projects under ~/.claude/projects/*/memory stop \
                     loading in Claude Code."
                ),
            }
        );
        let folder = mirror_dir.display().to_string();
        let current = current.get("autoMemoryDirectory");
        if let Some(replaces) = replaces("autoMemoryDirectory", current, &folder) {
            warning = format!("{replaces} {warning}");
        }
        if import {
            steps.push(Step {
                describe: format!(
                    "copy {} project memory folder(s) into {}/imported/",
                    projects.len(),
                    mirror_dir.display()
                ),
                warning: None,
                apply: Box::new({
                    let mirror_dir = mirror_dir.clone();
                    move || {
                        let copied = import_claude_memories(&mirror_dir)?;
                        println!("  imported {copied} file(s)");
                        Ok(())
                    }
                }),
            });
        }
        steps.push(Step {
            describe: format!(
                "set autoMemoryDirectory = {} in {}",
                mirror_dir.display(),
                claude_settings.display()
            ),
            warning: Some(warning),
            apply: Box::new(move || set_auto_memory_directory(&claude_settings, &mirror_dir)),
        });
    } else {
        steps.push(Step {
            describe: format!(
                "create the mirror folder {} (point {}'s memory there to mirror it)",
                mirror_dir.display(),
                harness.label
            ),
            warning: None,
            apply: Box::new(move || {
                std::fs::create_dir_all(&mirror_dir).map_err(|error| error.to_string())
            }),
        });
    }

    println!("Connecting {} to {}:", harness.label, config.vault);
    for step in &steps {
        println!("  - {}", step.describe);
        if let Some(warning) = &step.warning {
            println!("    note: {warning}");
        }
    }
    if dry_run {
        println!("(dry run: nothing changed)");
        return Ok(());
    }
    for step in steps {
        if let Some(warning) = &step.warning {
            eprintln!("{warning}");
        }
        if confirm(&format!("{}?", step.describe), yes)? {
            (step.apply)()?;
            println!("  done: {}", step.describe);
        } else {
            println!("  skipped: {}", step.describe);
        }
    }
    println!(
        "Done. Start {} anywhere and it has the `thock` tools; the skill tells it when to use them.",
        harness.label
    );
    Ok(())
}

fn set_auto_memory_directory(settings: &Path, mirror_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(mirror_dir).map_err(|error| error.to_string())?;
    edit_settings(settings, |object| {
        object.insert(
            "autoMemoryDirectory".into(),
            Value::String(mirror_dir.display().to_string()),
        );
        Ok(())
    })
}

fn set_vault_variable(settings: &Path, folder: &str) -> Result<(), String> {
    edit_settings(settings, |object| {
        object
            .entry("env")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| format!("`env` in {} isn't a JSON object", settings.display()))?
            .insert(VAULT_VARIABLE.into(), Value::String(folder.to_string()));
        Ok(())
    })
}

/// What to say before `current` is replaced by another value.
fn replaces(name: &str, current: Option<&Value>, new: &str) -> Option<String> {
    let current = match current? {
        Value::String(current) if current == new => return None,
        Value::String(current) => current.clone(),
        other => other.to_string(),
    };
    Some(format!(
        "{name} is already set. This replaces {current} with {new}."
    ))
}

/// The person's settings; none when there is no file yet. Any other file that
/// can't be read is an error, so that it is never written over.
fn read_settings(settings: &Path) -> Result<serde_json::Map<String, Value>, String> {
    let path = settings.display();
    let raw = match std::fs::read_to_string(settings) {
        Ok(raw) => raw,
        // A link that leads nowhere is not a missing file.
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && settings.symlink_metadata().is_err() =>
        {
            String::new()
        }
        Err(error) => {
            return Err(format!(
                "{path} couldn't be read, so it was left as it is: {error}"
            ));
        }
    };
    if raw.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_str(&raw) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(format!("{path} isn't a JSON object")),
        Err(error) => Err(format!("{path} isn't valid JSON: {error}")),
    }
}

/// Replaces the file at `path` in one step and keeps its permissions. A link
/// stays one: what it leads to is replaced.
fn replace_text(path: &Path, text: &str) -> std::io::Result<()> {
    let path = match path.symlink_metadata() {
        Ok(_) => path.canonicalize()?,
        Err(_) => path.to_path_buf(),
    };
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(text.as_bytes())?;
    if let Ok(metadata) = path.metadata() {
        file.as_file().set_permissions(metadata.permissions())?;
    }
    file.as_file().sync_all()?;
    file.persist(&path)?;
    Ok(())
}

fn edit_settings(
    settings: &Path,
    edit: impl FnOnce(&mut serde_json::Map<String, Value>) -> Result<(), String>,
) -> Result<(), String> {
    let mut object = read_settings(settings)?;
    edit(&mut object)?;
    let text = serde_json::to_string_pretty(&object).map_err(|error| error.to_string())?;
    replace_text(settings, &format!("{text}\n"))
        .map_err(|error| format!("{} couldn't be written: {error}", settings.display()))
}

fn update() -> Result<(), String> {
    let yes = std::env::args()
        .skip(2)
        .any(|arg| arg == "--yes" || arg == "-y");
    let home = Home::resolve();
    let config = home
        .load_config()
        .ok_or("not paired; run `thock-bridge pair` first")?;
    let skill = fetch_skill(&config)?;
    let canonical = canonical_skill_file();
    println!("{}", skill_report(&canonical, &skill));
    if !confirm(&format!("write {}?", canonical.display()), yes)? {
        println!("Nothing written.");
        return Ok(());
    }
    write_text(&canonical, &skill)?;
    println!("Updated {}", canonical.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_on_the_vaults_computer_is_told_its_folder() {
        for name in ["claude", "codex", "gemini"] {
            let harness = harness_for(name).unwrap();
            let folder = "/home/ana/My vault";
            let command = mcp_add_command(&harness, "thock-bridge", folder);
            assert!(command.contains(&format!("THOCK_VAULT={folder}")), "{name}");
            assert!(manual_block(&harness, "thock-bridge", folder).contains(folder));
            let elsewhere = mcp_add_command(&harness, "thock-bridge", "").join(" ");
            assert!(!elsewhere.contains("THOCK_VAULT"), "{name}");
            assert!(elsewhere.ends_with(&format!("thock-bridge serve --harness {}", harness.id)));
            assert!(!manual_block(&harness, "thock-bridge", "").contains("THOCK_VAULT"));
        }
    }

    #[test]
    fn the_vaults_folder_goes_beside_the_other_settings() {
        let folder = tempfile::tempdir().unwrap();
        let settings = folder.path().join("settings.json");
        std::fs::write(&settings, r#"{"model": "x", "env": {"A": "b"}}"#).unwrap();
        set_vault_variable(&settings, "/vault").unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(
            written,
            json!({"model": "x", "env": {"A": "b", "THOCK_VAULT": "/vault"}})
        );
    }

    #[test]
    fn settings_that_cant_be_read_are_left_as_they_are() {
        let folder = tempfile::tempdir().unwrap();
        let settings = folder.path().join("settings.json");
        let mirror = folder.path().join("mirror");
        for content in [&b"{\"model\": \"\xff\"}"[..], b"{\"model\": ", b"[]"] {
            std::fs::write(&settings, content).unwrap();
            set_vault_variable(&settings, "/vault").unwrap_err();
            set_auto_memory_directory(&settings, &mirror).unwrap_err();
            assert_eq!(std::fs::read(&settings).unwrap(), content);
        }
        std::fs::write(&settings, "").unwrap();
        set_vault_variable(&settings, "/vault").unwrap();
        assert!(!read_settings(&settings).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn settings_keep_their_permissions_and_their_link() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let folder = tempfile::tempdir().unwrap();
        let (real, link) = (folder.path().join("real.json"), folder.path().join("link"));
        std::fs::write(&real, "{}").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&real, &link).unwrap();
        set_vault_variable(&link, "/vault").unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(real.metadata().unwrap().permissions().mode() & 0o777, 0o640);
        assert!(std::fs::read_to_string(&real).unwrap().contains("/vault"));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2);

        std::fs::remove_file(&real).unwrap();
        set_vault_variable(&link, "/vault").unwrap_err();
        assert!(link.symlink_metadata().unwrap().is_symlink() && !real.exists());
    }

    #[test]
    fn only_another_value_is_said_to_be_replaced() {
        assert_eq!(replaces("X", None, "/new"), None);
        assert_eq!(replaces("X", Some(&json!("/new")), "/new"), None);
        let said = replaces("X", Some(&json!("/old")), "/new").unwrap();
        assert!(said.contains("replaces /old with /new"), "{said}");
    }
}
