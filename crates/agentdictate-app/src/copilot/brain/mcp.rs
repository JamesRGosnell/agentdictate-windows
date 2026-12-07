//! Generalized Model Context Protocol (MCP) knowledge connector.
//!
//! Calls a configured MCP server directly from Rust over Stdio or Streamable
//! HTTP, returning at most two bounded excerpts through the same untrusted
//! `<source>` envelope used by Personal HQ and Leadlord. MCP tool lists and
//! JSON schemas are never placed in LLM prompts.

use std::{
    ffi::OsString,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Mutex, OnceLock, mpsc},
    time::{Duration, Instant},
};

use agentdictate_core::{BrainSource, McpBrainSettings, McpTransport};
use anyhow::{Context, bail};
use serde_json::{Map, Value, json};

use super::{
    KnowledgeConnector, KnowledgeHit, KnowledgePage, MAX_RESPONSE, decode, hash_scope_parts,
};

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const MCP_STDIO_TIMEOUT: Duration = Duration::from_secs(6);
const MCP_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const MCP_HTTP_TOTAL_TIMEOUT: Duration = Duration::from_secs(6);
const MCP_HTTP_DELETE_TIMEOUT: Duration = Duration::from_millis(300);
const MCP_SHUTDOWN_GRACE: Duration = Duration::from_millis(100);
/// Safe base environment variables inherited by stdio MCP children. Using an
/// explicit allowlist keeps unrelated secrets (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`,
/// `GITHUB_TOKEN`, `BWS_ACCESS_TOKEN`, etc.) out of third-party MCP processes
/// unless explicitly configured in `McpBrainSettings::env`.
const ALLOWED_STDIO_BASE_ENV_VARS: [&str; 39] = [
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USERPROFILE",
    "USERNAME",
    "USER",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "PSMODULEPATH",
    "NODE_PATH",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "HOME",
    "LANG",
    "LC_ALL",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
];

trait McpRpcClient: Send {
    fn call(&mut self, method: &str, params: Value) -> anyhow::Result<Value>;
    fn notify(&mut self, method: &str, params: Option<Value>) -> anyhow::Result<()>;
    fn set_protocol_version(&mut self, _version: String) {}
}

pub(super) struct McpConnector {
    settings: McpBrainSettings,
    scope: String,
    client: Mutex<Box<dyn McpRpcClient>>,
}

impl McpConnector {
    pub(super) fn connect(settings: &McpBrainSettings) -> anyhow::Result<Self> {
        let mut client: Box<dyn McpRpcClient> = match settings.transport {
            McpTransport::Stdio => Box::new(StdioClient::spawn(settings, MCP_STDIO_TIMEOUT)?),
            McpTransport::Http => Box::new(HttpClient::new(settings)?),
        };
        initialize(client.as_mut())?;
        Ok(Self::from_client(settings.clone(), client))
    }

    fn from_client(settings: McpBrainSettings, client: Box<dyn McpRpcClient>) -> Self {
        let mut scope_parts: Vec<&str> = vec![
            "mcp",
            match settings.transport {
                McpTransport::Stdio => "stdio",
                McpTransport::Http => "http",
            },
            settings.command.trim(),
            settings.url.trim(),
            settings.bearer_token.trim(),
            settings.search_tool.trim(),
            settings.search_query_arg.trim(),
            settings.read_tool.trim(),
            settings.read_id_arg.trim(),
        ];
        for arg in &settings.args {
            scope_parts.push(arg.as_str());
        }
        scope_parts.push("--env--");
        for (key, value) in &settings.env {
            scope_parts.push(key.as_str());
            scope_parts.push(value.as_str());
        }
        let scope = hash_scope_parts(&scope_parts);
        Self {
            settings,
            scope,
            client: Mutex::new(client),
        }
    }

    fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let mut client = self
            .client
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        client.call(method, params)
    }
}

impl KnowledgeConnector for McpConnector {
    fn source(&self) -> BrainSource {
        BrainSource::Mcp
    }

    fn cache_scope(&self) -> Option<String> {
        Some(self.scope.clone())
    }

    fn parallel_reads(&self) -> bool {
        // Reuse the single initialized MCP session sequentially across at most two hits.
        false
    }

    fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<KnowledgeHit>> {
        let search_tool = self.settings.search_tool.trim();
        if !search_tool.is_empty() {
            let query_arg = match self.settings.search_query_arg.trim() {
                "" => "query",
                custom => custom,
            };
            let effective_query = if query.trim().is_empty() {
                "overview"
            } else {
                query
            };
            let mut arguments = Map::new();
            arguments.insert(
                query_arg.to_owned(),
                Value::String(effective_query.to_owned()),
            );
            let result = self.call(
                "tools/call",
                json!({
                    "name": search_tool,
                    "arguments": arguments,
                }),
            )?;
            return parse_search_tool_result(&result, search_tool, limit);
        }

        let result = self.call("resources/list", json!({}))?;
        let resources = result["resources"]
            .as_array()
            .context("MCP server returned no resources list.")?;
        Ok(rank_resources(resources, query, limit))
    }

    fn read_page(&self, hit: &KnowledgeHit) -> anyhow::Result<KnowledgePage> {
        let read_tool = self.settings.read_tool.trim();
        let has_real_id = !hit.id.is_empty() && hit.id_kind != "synthetic";
        if !read_tool.is_empty() && has_real_id {
            let id_arg = match self.settings.read_id_arg.trim() {
                "" => hit.id_kind,
                custom => custom,
            };
            let mut arguments = Map::new();
            arguments.insert(id_arg.to_owned(), Value::String(hit.id.clone()));
            let result = self.call(
                "tools/call",
                json!({
                    "name": read_tool,
                    "arguments": arguments,
                }),
            )?;
            return parse_read_tool_result(&result, hit);
        }

        if let Some(text) = &hit.inline_text {
            return Ok(KnowledgePage {
                title: hit
                    .title
                    .clone()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| fallback_title(hit)),
                revision: hit.revision.clone().unwrap_or_else(|| "live".to_owned()),
                text: text.clone(),
            });
        }

        if !read_tool.is_empty() {
            bail!("MCP search result had no page identifier.");
        }
        if hit.id.is_empty() {
            bail!("MCP search result had no readable content or resource URI.");
        }
        let result = self.call("resources/read", json!({ "uri": hit.id }))?;
        parse_resource_read_result(&result, hit)
    }
}

fn initialize(client: &mut dyn McpRpcClient) -> anyhow::Result<()> {
    let result = client.call(
        "initialize",
        json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "agentdictate",
                "version": env!("CARGO_PKG_VERSION"),
            },
        }),
    )?;
    let negotiated = result["protocolVersion"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(MCP_PROTOCOL_VERSION)
        .to_owned();
    client.set_protocol_version(negotiated);
    client.notify("notifications/initialized", None)?;
    Ok(())
}

fn fallback_title(hit: &KnowledgeHit) -> String {
    if hit.id.trim().is_empty() {
        "MCP source".to_owned()
    } else {
        hit.id.clone()
    }
}

/// Resolves commands like `npx` or `python3.11` against `PATH` and executable
/// extensions (`.COM`/`.EXE`/`.BAT`/`.CMD`) on Windows so `.cmd`/`.bat` shims
/// launch cleanly through Rust's `Command`.
fn resolve_stdio_program(program: &str, custom_path: Option<&str>) -> OsString {
    #[cfg(windows)]
    {
        const EXECUTABLE_EXTS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];
        let path = Path::new(program);
        let already_executable = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                EXECUTABLE_EXTS
                    .iter()
                    .any(|allowed| allowed[1..].eq_ignore_ascii_case(ext))
            });
        if !already_executable {
            let pathext =
                std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
            let mut exts: Vec<&str> = pathext
                .split(';')
                .map(str::trim)
                .filter(|ext| {
                    EXECUTABLE_EXTS
                        .iter()
                        .any(|allowed| ext.eq_ignore_ascii_case(allowed))
                })
                .collect();
            if exts.is_empty() {
                exts.extend_from_slice(&EXECUTABLE_EXTS);
            }
            if path.components().count() > 1 {
                if path.is_file() {
                    return OsString::from(program);
                }
                for ext in &exts {
                    let candidate = format!("{program}{ext}");
                    if Path::new(&candidate).is_file() {
                        return OsString::from(candidate);
                    }
                }
            } else {
                let path_env = custom_path
                    .map(OsString::from)
                    .or_else(|| std::env::var_os("PATH"));
                if let Some(path_env) = path_env {
                    for dir in std::env::split_paths(&path_env) {
                        for ext in &exts {
                            let candidate = dir.join(format!("{program}{ext}"));
                            if candidate.is_file() {
                                return candidate.into_os_string();
                            }
                        }
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = custom_path;
    OsString::from(program)
}

/// Builds the stdio child command for a configured MCP server.
fn configured_stdio_command(settings: &McpBrainSettings) -> anyhow::Result<Command> {
    let program = settings.command.trim();
    if program.is_empty() {
        bail!("Configure the MCP server command in settings.");
    }
    let custom_path = settings
        .env
        .iter()
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.as_str());
    let resolved = resolve_stdio_program(program, custom_path);
    let mut command = Command::new(resolved);
    command
        .args(&settings.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear();
    for (key, value) in std::env::vars_os() {
        if key.to_str().is_some_and(|name| {
            ALLOWED_STDIO_BASE_ENV_VARS
                .iter()
                .any(|allowed| name.eq_ignore_ascii_case(allowed))
        }) {
            command.env(key, value);
        }
    }
    for (key, value) in &settings.env {
        if !key.trim().is_empty() {
            command.env(key.trim(), value);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(command)
}

/// Kill-on-close Windows Job Object so dropping a stdio MCP client terminates
/// both the launcher (`cmd.exe`/`npx.cmd`) and any spawned grandchildren.
#[cfg(windows)]
struct ChildJobGuard(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
// SAFETY: A Windows Job Object HANDLE has no thread affinity and is closed once on Drop.
unsafe impl Send for ChildJobGuard {}

#[cfg(windows)]
impl ChildJobGuard {
    fn attach(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
        };
        // SAFETY: Creating an anonymous job object, configuring KILL_ON_JOB_CLOSE,
        // and assigning a live child handle; any failure closes the job cleanly.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if configured == 0 {
                CloseHandle(job);
                return None;
            }
            let assigned = AssignProcessToJobObject(job, child.as_raw_handle());
            if assigned == 0 {
                CloseHandle(job);
                return None;
            }
            Some(Self(job))
        }
    }
}

#[cfg(windows)]
impl Drop for ChildJobGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is owned by this guard and closed once.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

struct StdioClient {
    child: Child,
    #[cfg(windows)]
    job: Option<ChildJobGuard>,
    stdin: Option<ChildStdin>,
    stdout_rx: mpsc::Receiver<Result<String, String>>,
    next_id: u64,
    deadline: Instant,
}

impl StdioClient {
    fn spawn(settings: &McpBrainSettings, timeout: Duration) -> anyhow::Result<Self> {
        let mut command = configured_stdio_command(settings)?;
        let mut child = command.spawn().context("MCP server could not start.")?;
        #[cfg(windows)]
        let job = ChildJobGuard::attach(&child);
        let stdin = child
            .stdin
            .take()
            .context("MCP server stdin is unavailable.")?;
        let stdout = child
            .stdout
            .take()
            .context("MCP server stdout is unavailable.")?;
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("copilot-mcp-stdio".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                while let Ok(Some(line)) = read_bounded_line(&mut reader, MAX_RESPONSE as usize) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })
            .context("MCP stdio reader could not start.")?;
        Ok(Self {
            child,
            #[cfg(windows)]
            job,
            stdin: Some(stdin),
            stdout_rx: rx,
            next_id: 1,
            deadline: Instant::now() + timeout,
        })
    }

    fn send_message(&mut self, payload: &Value) -> anyhow::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .context("MCP server connection is closed.")?;
        let mut line = serde_json::to_string(payload)?;
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush())
            .context("Could not write to MCP server.")
    }
}

impl McpRpcClient for StdioClient {
    fn call(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send_message(&request)?;
        loop {
            let remaining = self
                .deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            if remaining.is_zero() {
                bail!("MCP server timed out.");
            }
            let raw = match self.stdout_rx.recv_timeout(remaining) {
                Ok(Ok(line)) => line,
                Ok(Err(error)) => bail!("{error}"),
                Err(mpsc::RecvTimeoutError::Timeout) => bail!("MCP server timed out."),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("MCP server closed its connection before replying.")
                }
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let message: Value = serde_json::from_str(trimmed)
                .context("MCP server returned an unreadable response.")?;
            if let Some(result) = extract_rpc_response(&message, id, method)? {
                return Ok(result);
            }
        }
    }

    fn notify(&mut self, method: &str, params: Option<Value>) -> anyhow::Result<()> {
        let payload = match params {
            Some(params) => json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params,
            }),
            None => json!({
                "jsonrpc": "2.0",
                "method": method,
            }),
        };
        self.send_message(&payload)
    }
}

impl Drop for StdioClient {
    fn drop(&mut self) {
        // Close stdin first so well-behaved stdio servers exit cleanly on EOF.
        drop(self.stdin.take());
        let start = Instant::now();
        while start.elapsed() < MCP_SHUTDOWN_GRACE {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        #[cfg(windows)]
        drop(self.job.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reads one `\n`-terminated line up to `max_bytes`, draining any overflow
/// bytes through the newline so a runaway server cannot exhaust memory.
fn read_bounded_line(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> std::io::Result<Option<Result<String, String>>> {
    let mut buf = Vec::new();
    let mut exceeded = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() && !exceeded {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !exceeded {
                let remaining = max_bytes.saturating_sub(buf.len());
                if pos > remaining {
                    exceeded = true;
                } else {
                    buf.extend_from_slice(&available[..pos]);
                }
            }
            reader.consume(pos + 1);
            break;
        }
        let len = available.len();
        if !exceeded {
            if buf.len() + len > max_bytes {
                exceeded = true;
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(len);
    }
    if exceeded {
        return Ok(Some(Err("MCP response exceeded its size limit.".into())));
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    match String::from_utf8(buf) {
        Ok(line) => Ok(Some(Ok(line))),
        Err(_) => Ok(Some(Err("MCP server returned non-UTF-8 output.".into()))),
    }
}

/// Shared pooled HTTP client for Streamable HTTP MCP requests.
fn mcp_http_client() -> anyhow::Result<reqwest::blocking::Client> {
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(MCP_HTTP_CONNECT_TIMEOUT)
                .timeout(MCP_HTTP_TOTAL_TIMEOUT)
                .pool_idle_timeout(Duration::from_secs(60))
                .build()
                .map_err(|error| error.to_string())
        })
        .clone()
        .map_err(anyhow::Error::msg)
}

fn validate_mcp_url(value: &str) -> anyhow::Result<reqwest::Url> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        bail!("Configure the MCP server URL in settings.");
    }
    let url = reqwest::Url::parse(trimmed).context("MCP server URL is invalid.")?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !(url.scheme() == "https" || (url.scheme() == "http" && local))
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("MCP server must use HTTPS or a loopback HTTP URL without embedded credentials.");
    }
    Ok(url)
}

struct HttpClient {
    client: reqwest::blocking::Client,
    url: reqwest::Url,
    bearer_token: String,
    session_id: Option<String>,
    protocol_version: Option<String>,
    next_id: u64,
    deadline: Instant,
}

impl HttpClient {
    fn new(settings: &McpBrainSettings) -> anyhow::Result<Self> {
        let url = validate_mcp_url(&settings.url)?;
        let client = mcp_http_client()?;
        Ok(Self {
            client,
            url,
            bearer_token: settings.bearer_token.trim().to_owned(),
            session_id: None,
            protocol_version: None,
            next_id: 1,
            deadline: Instant::now() + MCP_HTTP_TOTAL_TIMEOUT,
        })
    }

    fn post_json(&mut self, payload: &Value) -> anyhow::Result<reqwest::blocking::Response> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .context("MCP server timed out.")?;
        let mut request = self
            .client
            .post(self.url.clone())
            .timeout(remaining)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .json(payload);
        if !self.bearer_token.is_empty() {
            request = request.bearer_auth(&self.bearer_token);
        }
        if let Some(session_id) = &self.session_id {
            request = request.header("Mcp-Session-Id", session_id);
        }
        if let Some(version) = &self.protocol_version {
            request = request.header("MCP-Protocol-Version", version);
        }
        let response = request.send().context("MCP server could not be reached.")?;
        if let Some(session_id) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            self.session_id = Some(session_id.to_owned());
        }
        if !response.status().is_success() {
            bail!("MCP HTTP request failed ({}).", response.status());
        }
        Ok(response)
    }
}

impl Drop for HttpClient {
    fn drop(&mut self) {
        let Some(session_id) = self.session_id.take() else {
            return;
        };
        // Send session cleanup off the answer path so teardown never adds
        // up to 300 ms of latency to brain-backed replies.
        let client = self.client.clone();
        let url = self.url.clone();
        let bearer_token = self.bearer_token.clone();
        let protocol_version = self.protocol_version.clone();
        let _ = std::thread::Builder::new()
            .name("copilot-mcp-cleanup".into())
            .spawn(move || {
                let mut request = client
                    .delete(url)
                    .timeout(MCP_HTTP_DELETE_TIMEOUT)
                    .header("Mcp-Session-Id", &session_id);
                if !bearer_token.is_empty() {
                    request = request.bearer_auth(&bearer_token);
                }
                if let Some(version) = &protocol_version {
                    request = request.header("MCP-Protocol-Version", version);
                }
                let _ = request.send();
            });
    }
}

impl McpRpcClient for HttpClient {
    fn call(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let response = self.post_json(&payload)?;
        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
        if is_sse {
            parse_sse_rpc_response(response, id, method)
        } else {
            let value = decode(response)?;
            extract_rpc_response(&value, id, method)?
                .context("MCP server returned no matching JSON-RPC response.")
        }
    }

    fn notify(&mut self, method: &str, params: Option<Value>) -> anyhow::Result<()> {
        let payload = match params {
            Some(params) => json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params,
            }),
            None => json!({
                "jsonrpc": "2.0",
                "method": method,
            }),
        };
        let _ = self.post_json(&payload)?;
        Ok(())
    }

    fn set_protocol_version(&mut self, version: String) {
        self.protocol_version = Some(version);
    }
}

/// Incrementally parses an SSE stream event-by-event and returns as soon as
/// the matching JSON-RPC response arrives, without waiting for EOF on keep-alive streams.
fn parse_sse_rpc_response(
    reader: impl Read,
    expected_id: u64,
    method: &str,
) -> anyhow::Result<Value> {
    let mut reader = BufReader::new(reader);
    let mut total_bytes = 0usize;
    let mut event_data = String::new();
    let max_bytes = MAX_RESPONSE as usize;
    loop {
        let remaining = max_bytes.saturating_sub(total_bytes);
        match read_bounded_line(&mut reader, remaining)? {
            Some(Ok(line)) => {
                total_bytes = total_bytes.saturating_add(line.len() + 1);
                if total_bytes > max_bytes {
                    bail!("MCP response exceeded its size limit.");
                }
                if line.is_empty() {
                    if !event_data.is_empty() {
                        let parsed: Value = serde_json::from_str(&event_data)
                            .context("MCP server returned unreadable SSE JSON.")?;
                        if let Some(result) = extract_rpc_response(&parsed, expected_id, method)? {
                            return Ok(result);
                        }
                        event_data.clear();
                    }
                    continue;
                }
                if let Some(data) = line.strip_prefix("data:") {
                    let data = data.strip_prefix(' ').unwrap_or(data);
                    if !event_data.is_empty() {
                        event_data.push('\n');
                    }
                    event_data.push_str(data);
                }
            }
            Some(Err(message)) => bail!("{message}"),
            None => {
                if !event_data.is_empty() {
                    let parsed: Value = serde_json::from_str(&event_data)
                        .context("MCP server returned unreadable SSE JSON.")?;
                    if let Some(result) = extract_rpc_response(&parsed, expected_id, method)? {
                        return Ok(result);
                    }
                }
                break;
            }
        }
    }
    bail!("MCP server SSE stream ended without a matching response.")
}

/// Extracts the JSON-RPC `result` for `expected_id`, ignoring server notifications
/// or unrelated messages and surfacing JSON-RPC errors cleanly.
fn extract_rpc_response(
    message: &Value,
    expected_id: u64,
    method: &str,
) -> anyhow::Result<Option<Value>> {
    if let Some(batch) = message.as_array() {
        for item in batch {
            if let Some(found) = extract_rpc_response(item, expected_id, method)? {
                return Ok(Some(found));
            }
        }
        return Ok(None);
    }
    let Some(msg_id) = message.get("id") else {
        // Server notification (no `id`).
        return Ok(None);
    };
    let matches_id = msg_id.as_u64() == Some(expected_id)
        || msg_id.as_str().and_then(|s| s.parse::<u64>().ok()) == Some(expected_id);
    if !matches_id {
        return Ok(None);
    }
    if message.get("method").is_some() {
        // Server-initiated request reusing an id; ignore.
        return Ok(None);
    }
    if let Some(error) = message.get("error") {
        let summary = error["message"]
            .as_str()
            .map(|text| text.chars().take(160).collect::<String>())
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| "unknown error".to_owned());
        bail!("MCP {method} failed: {summary}");
    }
    let result = message
        .get("result")
        .cloned()
        .context("MCP server returned no result.")?;
    Ok(Some(result))
}

fn parse_search_tool_result(
    result: &Value,
    tool_name: &str,
    limit: usize,
) -> anyhow::Result<Vec<KnowledgeHit>> {
    if result["isError"].as_bool() == Some(true) {
        let detail = tool_error_detail(result);
        bail!("MCP tool '{tool_name}' returned an error: {detail}");
    }

    // 1. Prefer structuredContent when present.
    if let Some(structured) = result.get("structuredContent")
        && let Some(items) = extract_hit_array(structured)
    {
        return Ok(items
            .iter()
            .filter_map(hit_from_json_value)
            .take(limit)
            .collect());
    }

    let content = result["content"]
        .as_array()
        .context("MCP search tool returned no content.")?;

    // 2. Inspect content blocks: JSON-encoded hit arrays, embedded resources, or plain text.
    let mut hits = Vec::new();
    for block in content {
        if hits.len() >= limit {
            break;
        }
        match block["type"].as_str() {
            Some("resource") => {
                if let Some(resource) = block.get("resource") {
                    let uri = resource["uri"].as_str().unwrap_or_default().to_owned();
                    let text = resource["text"].as_str().map(str::to_owned);
                    if !uri.is_empty() || text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
                        hits.push(KnowledgeHit {
                            id: uri.clone(),
                            id_kind: "uri",
                            title: resource["name"]
                                .as_str()
                                .or(resource["title"].as_str())
                                .map(str::to_owned)
                                .or_else(|| (!uri.is_empty()).then_some(uri)),
                            revision: extract_revision(resource),
                            inline_text: text,
                        });
                    }
                }
            }
            Some("text") => {
                let Some(text) = block["text"].as_str() else {
                    continue;
                };
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if (trimmed.starts_with('{') || trimmed.starts_with('['))
                    && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                    && let Some(items) = extract_hit_array(&parsed)
                {
                    for item in items.iter().filter_map(hit_from_json_value) {
                        if hits.len() >= limit {
                            break;
                        }
                        hits.push(item);
                    }
                    continue;
                }
                hits.push(KnowledgeHit {
                    id: String::new(),
                    id_kind: "synthetic",
                    title: Some(tool_name.to_owned()),
                    revision: None,
                    inline_text: Some(trimmed.to_owned()),
                });
            }
            _ => {}
        }
    }
    Ok(hits)
}

fn parse_read_tool_result(result: &Value, hit: &KnowledgeHit) -> anyhow::Result<KnowledgePage> {
    if result["isError"].as_bool() == Some(true) {
        let detail = tool_error_detail(result);
        bail!("MCP read tool returned an error: {detail}");
    }

    if let Some(structured) = result.get("structuredContent")
        && let Some(page) = page_from_structured(structured, hit)
    {
        return Ok(page);
    }

    let content = result["content"]
        .as_array()
        .context("MCP read tool returned no content.")?;

    let mut text_parts = Vec::new();
    for block in content {
        match block["type"].as_str() {
            Some("resource") => {
                if let Some(text) = block["resource"]["text"].as_str()
                    && !text.trim().is_empty()
                {
                    text_parts.push(text.to_owned());
                }
            }
            Some("text") => {
                let Some(text) = block["text"].as_str() else {
                    continue;
                };
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.starts_with('{')
                    && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                    && let Some(page) = page_from_structured(&parsed, hit)
                {
                    return Ok(page);
                }
                text_parts.push(text.to_owned());
            }
            _ => {}
        }
    }
    if text_parts.is_empty() {
        bail!("MCP read tool returned no readable text.");
    }
    Ok(KnowledgePage {
        title: hit
            .title
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| fallback_title(hit)),
        revision: hit.revision.clone().unwrap_or_else(|| "live".to_owned()),
        text: text_parts.join("\n\n"),
    })
}

fn parse_resource_read_result(result: &Value, hit: &KnowledgeHit) -> anyhow::Result<KnowledgePage> {
    let contents = result["contents"]
        .as_array()
        .context("MCP resource read returned no contents.")?;
    let mut parts = Vec::new();
    let mut revision = hit.revision.clone();
    for item in contents {
        if revision.is_none() {
            revision = extract_revision(item);
        }
        if let Some(text) = item["text"].as_str()
            && !text.trim().is_empty()
        {
            parts.push(text.to_owned());
        }
    }
    if parts.is_empty() {
        bail!("MCP resource returned no text content.");
    }
    Ok(KnowledgePage {
        title: hit
            .title
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| fallback_title(hit)),
        revision: revision.unwrap_or_else(|| "live".to_owned()),
        text: parts.join("\n\n"),
    })
}

fn page_from_structured(value: &Value, hit: &KnowledgeHit) -> Option<KnowledgePage> {
    let text = value["body"]
        .as_str()
        .or_else(|| value["content"].as_str())
        .or_else(|| value["text"].as_str())
        .or_else(|| value["markdown"].as_str())?;
    let title = value["title"]
        .as_str()
        .or_else(|| value["name"].as_str())
        .map(str::to_owned)
        .or_else(|| hit.title.clone())
        .unwrap_or_else(|| fallback_title(hit));
    let revision = extract_revision(value)
        .or_else(|| hit.revision.clone())
        .unwrap_or_else(|| "live".to_owned());
    Some(KnowledgePage {
        title,
        revision,
        text: text.to_owned(),
    })
}

fn extract_hit_array(value: &Value) -> Option<&[Value]> {
    if let Some(arr) = value.as_array() {
        return Some(arr.as_slice());
    }
    for key in [
        "items",
        "results",
        "pages",
        "documents",
        "hits",
        "matches",
        "resources",
    ] {
        if let Some(arr) = value.get(key).and_then(Value::as_array) {
            return Some(arr.as_slice());
        }
    }
    None
}

fn hit_from_json_value(item: &Value) -> Option<KnowledgeHit> {
    if let Some(text) = item.as_str() {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        return Some(KnowledgeHit {
            id: String::new(),
            id_kind: "id",
            title: Some("MCP source".to_owned()),
            revision: None,
            inline_text: Some(trimmed.to_owned()),
        });
    }
    let obj = item.as_object()?;
    let (id, id_kind) = if let Some(uri) = obj.get("uri").and_then(Value::as_str) {
        (uri.to_owned(), "uri")
    } else if let Some(path) = obj.get("path").and_then(Value::as_str) {
        (path.to_owned(), "path")
    } else if let Some(id) = obj
        .get("id")
        .or_else(|| obj.get("slug"))
        .or_else(|| obj.get("key"))
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_u64().map(|n| n.to_string()))
        })
    {
        (id, "id")
    } else {
        (String::new(), "id")
    };
    let title = obj
        .get("title")
        .or_else(|| obj.get("name"))
        .or_else(|| obj.get("heading"))
        .or_else(|| obj.get("path"))
        .or_else(|| obj.get("uri"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let inline_text = obj
        .get("body")
        .or_else(|| obj.get("content"))
        .or_else(|| obj.get("text"))
        .or_else(|| obj.get("markdown"))
        .or_else(|| obj.get("excerpt"))
        .or_else(|| obj.get("snippet"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if id.is_empty() && inline_text.is_none() {
        return None;
    }
    Some(KnowledgeHit {
        id,
        id_kind,
        title,
        revision: extract_revision(item),
        inline_text,
    })
}

/// Extracts only strong revision validators (`revision` or `etag`) so mutable
/// metadata fields like `version` never cause stale cache hits.
fn extract_revision(value: &Value) -> Option<String> {
    for key in ["revision", "etag"] {
        if let Some(field) = value.get(key).filter(|field| !field.is_null()) {
            return Some(match field.as_str() {
                Some(text) => text.to_owned(),
                None => field.to_string(),
            });
        }
    }
    None
}

fn tool_error_detail(result: &Value) -> String {
    result["content"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find_map(|item| item["text"].as_str())
                .map(|text| text.chars().take(160).collect::<String>())
        })
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| "tool execution failed".to_owned())
}

/// Ranks MCP resources locally in Rust so zero resource catalogs are sent to the LLM.
fn rank_resources(resources: &[Value], query: &str, limit: usize) -> Vec<KnowledgeHit> {
    let tokens = query_tokens(query);
    let mut scored: Vec<(usize, usize, KnowledgeHit)> = Vec::new();
    for (index, resource) in resources.iter().enumerate() {
        let Some(uri) = resource["uri"]
            .as_str()
            .filter(|uri| !uri.trim().is_empty())
        else {
            continue;
        };
        let name = resource["name"].as_str().unwrap_or_default();
        let description = resource["description"].as_str().unwrap_or_default();
        let score = if tokens.is_empty() {
            1
        } else {
            let name_words = field_words(name);
            let desc_words = field_words(description);
            let uri_words = field_words(uri);
            let mut total = 0usize;
            for token in &tokens {
                if words_match(&name_words, token) {
                    total += 3;
                }
                if words_match(&desc_words, token) {
                    total += 2;
                }
                if words_match(&uri_words, token) {
                    total += 1;
                }
            }
            total
        };
        if score == 0 {
            continue;
        }
        scored.push((
            score,
            index,
            KnowledgeHit {
                id: uri.to_owned(),
                id_kind: "uri",
                title: (!name.trim().is_empty())
                    .then(|| name.to_owned())
                    .or_else(|| Some(uri.to_owned())),
                revision: extract_revision(resource),
                inline_text: None,
            },
        ));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, hit)| hit)
        .collect()
}

fn field_words(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn words_match(words: &[String], token: &str) -> bool {
    let prefix_ok = token.chars().count() >= 3;
    words
        .iter()
        .any(|word| word == token || (prefix_ok && word.starts_with(token)))
}

fn query_tokens(query: &str) -> Vec<String> {
    const STOP_WORDS: &[&str] = &[
        "about", "an", "and", "are", "as", "at", "be", "by", "can", "could", "did", "do", "does",
        "for", "from", "has", "have", "how", "in", "is", "it", "my", "of", "on", "or", "our",
        "should", "so", "that", "the", "them", "they", "this", "to", "up", "us", "was", "we",
        "were", "what", "when", "where", "which", "who", "will", "with", "would", "you", "your",
    ];
    let mut tokens = Vec::new();
    for raw in query.split(|ch: char| !ch.is_alphanumeric()) {
        let word = raw.to_lowercase();
        if word.chars().count() >= 2
            && !STOP_WORDS.contains(&word.as_str())
            && !tokens.contains(&word)
        {
            tokens.push(word);
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        io::Cursor,
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use super::*;
    use crate::copilot::brain::{PAGE_CHARS, retrieve};

    struct MockRpcClient {
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        responses: VecDeque<anyhow::Result<Value>>,
    }

    impl MockRpcClient {
        fn new(responses: Vec<anyhow::Result<Value>>) -> (Self, Arc<Mutex<Vec<(String, Value)>>>) {
            let calls = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    calls: Arc::clone(&calls),
                    responses: responses.into(),
                },
                calls,
            )
        }
    }

    impl McpRpcClient for MockRpcClient {
        fn call(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
            self.calls.lock().unwrap().push((method.to_owned(), params));
            self.responses
                .pop_front()
                .unwrap_or_else(|| bail!("unexpected MCP call: {method}"))
        }

        fn notify(&mut self, method: &str, params: Option<Value>) -> anyhow::Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push((method.to_owned(), params.unwrap_or(Value::Null)));
            Ok(())
        }
    }

    #[test]
    fn mcp_url_validation_allows_https_and_loopback_and_rejects_unsafe_urls() {
        assert!(validate_mcp_url("https://mcp.example.com/v1/mcp").is_ok());
        assert!(validate_mcp_url("http://127.0.0.1:8787/mcp").is_ok());
        assert!(validate_mcp_url("http://localhost:3000/mcp").is_ok());
        assert!(validate_mcp_url("http://[::1]:3000/mcp").is_ok());
        for bad in [
            "",
            "http://remote.example.com/mcp",
            "https://user:secret@mcp.example.com/mcp",
            "file:///etc/passwd",
        ] {
            assert!(validate_mcp_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn stdio_command_keeps_env_secrets_out_of_arguments() {
        let mut settings = McpBrainSettings {
            transport: McpTransport::Stdio,
            command: "node".into(),
            args: vec!["server.js".into(), "--readonly".into()],
            ..McpBrainSettings::default()
        };
        settings
            .env
            .insert("KNOWLEDGE_API_KEY".into(), "synthetic-mcp-secret".into());
        let cmd = configured_stdio_command(&settings).unwrap();
        assert!(cmd.get_envs().any(|(key, value)| {
            key == "KNOWLEDGE_API_KEY"
                && value == Some(std::ffi::OsStr::new("synthetic-mcp-secret"))
        }));
        // Allowlisted child env never inherits arbitrary ambient secrets.
        for secret_var in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GITHUB_TOKEN",
            "BWS_ACCESS_TOKEN",
            "HQ_CONVEX_URL",
        ] {
            assert!(
                !cmd.get_envs()
                    .any(|(key, value)| key == secret_var && value.is_some()),
                "ambient secret {secret_var} must not leak into MCP child env"
            );
        }
        assert!(
            !cmd.get_args()
                .any(|arg| arg.to_string_lossy().contains("synthetic-mcp-secret"))
        );
        assert!(configured_stdio_command(&McpBrainSettings::default()).is_err());
    }

    #[test]
    fn bounded_line_reader_handles_crlf_and_rejects_oversized_lines() {
        let mut reader = BufReader::new(Cursor::new(b"{\"id\":1}\r\n{\"id\":2}\n".to_vec()));
        assert_eq!(
            read_bounded_line(&mut reader, 64).unwrap(),
            Some(Ok("{\"id\":1}".into()))
        );
        assert_eq!(
            read_bounded_line(&mut reader, 64).unwrap(),
            Some(Ok("{\"id\":2}".into()))
        );
        assert_eq!(read_bounded_line(&mut reader, 64).unwrap(), None);

        let oversized = format!("{}\n{}", "x".repeat(128), "{\"id\":3}\n");
        let mut reader = BufReader::new(Cursor::new(oversized.into_bytes()));
        assert!(
            read_bounded_line(&mut reader, 64)
                .unwrap()
                .unwrap()
                .is_err()
        );
        // Reader stayed synced on the newline boundary.
        assert_eq!(
            read_bounded_line(&mut reader, 64).unwrap(),
            Some(Ok("{\"id\":3}".into()))
        );
    }

    #[test]
    fn sse_response_parser_skips_notifications_and_enforces_size_limit() {
        let sse = concat!(
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"data\":\"log\"}}\n\n",
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"resources\":[]}}\n\n",
        );
        let result = parse_sse_rpc_response(sse.as_bytes(), 7, "resources/list").unwrap();
        assert_eq!(result, json!({ "resources": [] }));

        let huge = vec![b'a'; MAX_RESPONSE as usize + 1];
        assert!(parse_sse_rpc_response(huge.as_slice(), 7, "resources/list").is_err());
    }

    #[test]
    fn sse_response_parser_returns_immediately_without_waiting_for_stream_eof() {
        struct HangingAfterPayload {
            payload: Cursor<Vec<u8>>,
            returned_payload: bool,
        }
        impl Read for HangingAfterPayload {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.returned_payload {
                    let n = self.payload.read(buf)?;
                    if n > 0 {
                        return Ok(n);
                    }
                    self.returned_payload = true;
                }
                panic!("incremental SSE parser must not read past matching event boundary");
            }
        }
        let stream = HangingAfterPayload {
            payload: Cursor::new(
                b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{\"ok\":true}}\n\n"
                    .to_vec(),
            ),
            returned_payload: false,
        };
        let result = parse_sse_rpc_response(stream, 9, "tools/call").unwrap();
        assert_eq!(result, json!({ "ok": true }));
    }

    #[test]
    fn plain_text_search_hit_uses_inline_text_even_when_read_tool_is_configured() {
        let (mock, calls) = MockRpcClient::new(vec![Ok(json!({
            "content": [{ "type": "text", "text": "Direct answer excerpt without page id." }]
        }))]);
        let settings = McpBrainSettings {
            transport: McpTransport::Stdio,
            command: "mock-inline".into(),
            search_tool: "search_kb".into(),
            read_tool: "read_kb".into(),
            ..McpBrainSettings::default()
        };
        let connector = McpConnector::from_client(settings, Box::new(mock));
        let rendered = retrieve(&connector, "").unwrap();
        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].1,
            json!({ "name": "search_kb", "arguments": { "query": "overview" } })
        );
        assert!(rendered.contains("Direct answer excerpt without page id."));
    }

    #[test]
    fn resource_ranking_supports_non_ascii_unicode_queries() {
        let resources = vec![
            json!({ "uri": "kb://roadmap", "name": "Roadmap", "description": "English milestones" }),
            json!({ "uri": "kb://equipe", "name": "Équipe Produit", "description": "Tarifs et stratégie" }),
        ];
        let ranked = rank_resources(&resources, "Quelle est la stratégie de l'équipe ?", 2);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].id, "kb://equipe");
    }

    #[test]
    fn search_tool_with_inline_excerpts_enforces_bounds_and_never_calls_tools_list() {
        let (mock, calls) = MockRpcClient::new(vec![Ok(json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string(&json!({
                    "items": [
                        { "id": "p1", "title": "Pricing", "revision": 5, "body": "a".repeat(PAGE_CHARS + 500) },
                        { "id": "p2", "title": "Security", "revision": 2, "body": "SOC 2 Type II certified." },
                        { "id": "p3", "title": "Overflow", "revision": 1, "body": "Must not be included." }
                    ]
                })).unwrap()
            }]
        }))]);
        let settings = McpBrainSettings {
            transport: McpTransport::Stdio,
            command: "mock-mcp".into(),
            search_tool: "knowledge_search".into(),
            search_query_arg: "q".into(),
            ..McpBrainSettings::default()
        };
        let connector = McpConnector::from_client(settings, Box::new(mock));
        let rendered = retrieve(&connector, "pricing and security").unwrap();

        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "tools/call");
        assert_eq!(
            recorded[0].1,
            json!({ "name": "knowledge_search", "arguments": { "q": "pricing and security" } })
        );
        assert!(rendered.contains("Selected brain: MCP server."));
        assert!(rendered.contains("title=\"Pricing\" revision=5"));
        assert!(rendered.contains("title=\"Security\" revision=2"));
        assert!(rendered.contains("SOC 2 Type II certified."));
        assert!(!rendered.contains("Overflow"));
        assert!(!rendered.contains("Must not be included."));
        assert!(rendered.chars().count() < PAGE_CHARS * 2 + 500);
    }

    #[test]
    fn search_and_read_tools_cache_pages_by_revision() {
        let settings = McpBrainSettings {
            transport: McpTransport::Stdio,
            command: "mock-cache-mcp".into(),
            search_tool: "find_pages".into(),
            read_tool: "read_page".into(),
            ..McpBrainSettings::default()
        };

        // First call: searches and reads doc-1 rev 10.
        let (mock1, calls1) = MockRpcClient::new(vec![
            Ok(json!({
                "structuredContent": {
                    "items": [{ "path": "docs/sla.md", "title": "SLA", "revision": 10 }]
                }
            })),
            Ok(json!({
                "content": [{ "type": "text", "text": "99.95% uptime SLA." }]
            })),
        ]);
        let connector1 = McpConnector::from_client(settings.clone(), Box::new(mock1));
        let first = retrieve(&connector1, "SLA").unwrap();
        assert!(first.contains("99.95% uptime SLA."));
        assert_eq!(calls1.lock().unwrap().len(), 2);
        assert_eq!(
            calls1.lock().unwrap()[1].1,
            json!({ "name": "read_page", "arguments": { "path": "docs/sla.md" } })
        );

        // Second call with the same revision hits the shared revision cache without invoking read_page.
        let (mock2, calls2) = MockRpcClient::new(vec![Ok(json!({
            "structuredContent": {
                "items": [{ "path": "docs/sla.md", "title": "SLA", "revision": 10 }]
            }
        }))]);
        let connector2 = McpConnector::from_client(settings, Box::new(mock2));
        let second = retrieve(&connector2, "SLA").unwrap();
        assert!(second.contains("99.95% uptime SLA."));
        assert_eq!(calls2.lock().unwrap().len(), 1);
    }

    #[test]
    fn resources_fallback_ranks_matches_and_reads_bounded_excerpts() {
        let (mock, calls) = MockRpcClient::new(vec![
            Ok(json!({
                "resources": [
                    { "uri": "kb://roadmap", "name": "Q4 Roadmap", "description": "Product milestones" },
                    { "uri": "kb://pricing", "name": "Pricing Guide", "description": "Enterprise seats and billing" },
                    { "uri": "kb://discounts", "name": "Volume Discounts", "description": "Enterprise seat pricing tiers" }
                ]
            })),
            Ok(json!({
                "contents": [{ "uri": "kb://pricing", "text": "Team plan is $49/seat." }]
            })),
            Ok(json!({
                "contents": [{ "uri": "kb://discounts", "text": "20% off over 100 seats." }]
            })),
        ]);
        let settings = McpBrainSettings {
            transport: McpTransport::Stdio,
            command: "mock-resources-mcp".into(),
            ..McpBrainSettings::default()
        };
        let connector = McpConnector::from_client(settings, Box::new(mock));
        let rendered = retrieve(&connector, "What is enterprise seat pricing?").unwrap();

        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].0, "resources/list");
        assert_eq!(recorded[1].0, "resources/read");
        assert_eq!(recorded[1].1, json!({ "uri": "kb://pricing" }));
        assert_eq!(recorded[2].0, "resources/read");
        assert_eq!(recorded[2].1, json!({ "uri": "kb://discounts" }));
        assert!(rendered.contains("Team plan is $49/seat."));
        assert!(rendered.contains("20% off over 100 seats."));
        assert!(!rendered.contains("Q4 Roadmap"));
    }

    #[test]
    fn tool_errors_and_empty_matches_stay_distinct() {
        let (mock_err, _) = MockRpcClient::new(vec![Ok(json!({
            "isError": true,
            "content": [{ "type": "text", "text": "index offline" }]
        }))]);
        let settings = McpBrainSettings {
            transport: McpTransport::Stdio,
            command: "mock-err".into(),
            search_tool: "search".into(),
            ..McpBrainSettings::default()
        };
        let connector = McpConnector::from_client(settings.clone(), Box::new(mock_err));
        assert!(
            retrieve(&connector, "pricing")
                .unwrap_err()
                .to_string()
                .contains("index offline")
        );

        let (mock_empty, _) = MockRpcClient::new(vec![Ok(json!({
            "content": [{ "type": "text", "text": "{\"items\":[]}" }]
        }))]);
        let connector_empty = McpConnector::from_client(settings, Box::new(mock_empty));
        assert!(
            retrieve(&connector_empty, "pricing")
                .unwrap()
                .contains("No matching pages were returned")
        );
    }

    #[test]
    fn streamable_http_mcp_connector_handles_handshake_session_and_sse() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let request_count = Arc::new(AtomicUsize::new(0));
        let count_for_server = Arc::clone(&request_count);

        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                count_for_server.fetch_add(1, Ordering::Relaxed);
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut headers = Vec::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                    headers.push(trimmed.to_owned());
                }
                assert!(
                    headers
                        .iter()
                        .any(|h| h.eq_ignore_ascii_case("authorization: bearer test-mcp-token")),
                    "missing bearer header: {headers:?}"
                );
                if request_line.starts_with("DELETE ") {
                    assert!(
                        headers
                            .iter()
                            .any(|h| h.eq_ignore_ascii_case("mcp-session-id: sess-42"))
                    );
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .unwrap();
                    continue;
                }
                let mut body = vec![0u8; content_length];
                reader.read_exact(&mut body).unwrap();
                let rpc: Value = serde_json::from_slice(&body).unwrap();
                let method = rpc["method"].as_str().unwrap();
                match method {
                    "initialize" => {
                        let resp = json!({
                            "jsonrpc": "2.0",
                            "id": rpc["id"],
                            "result": {
                                "protocolVersion": MCP_PROTOCOL_VERSION,
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "test-mcp", "version": "1.0" }
                            }
                        })
                        .to_string();
                        let http = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            resp.len(),
                            resp
                        );
                        stream.write_all(http.as_bytes()).unwrap();
                    }
                    "notifications/initialized" => {
                        assert!(
                            headers
                                .iter()
                                .any(|h| h.eq_ignore_ascii_case("mcp-session-id: sess-42")),
                            "missing session header: {headers:?}"
                        );
                        assert!(headers.iter().any(|h| {
                            h.eq_ignore_ascii_case(&format!(
                                "mcp-protocol-version: {MCP_PROTOCOL_VERSION}"
                            ))
                        }));
                        stream
                            .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .unwrap();
                    }
                    "tools/call" => {
                        assert!(
                            headers
                                .iter()
                                .any(|h| h.eq_ignore_ascii_case("mcp-session-id: sess-42"))
                        );
                        assert!(headers.iter().any(|h| {
                            h.eq_ignore_ascii_case(&format!(
                                "mcp-protocol-version: {MCP_PROTOCOL_VERSION}"
                            ))
                        }));
                        let sse_payload = format!(
                            "event: message\ndata: {}\n\n",
                            json!({
                                "jsonrpc": "2.0",
                                "id": rpc["id"],
                                "result": {
                                    "content": [{
                                        "type": "text",
                                        "text": "HTTP MCP excerpt: Starter is $19/mo."
                                    }]
                                }
                            })
                        );
                        let http = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            sse_payload.len(),
                            sse_payload
                        );
                        stream.write_all(http.as_bytes()).unwrap();
                    }
                    other => panic!("unexpected MCP method: {other}"),
                }
            }
        });

        let settings = McpBrainSettings {
            transport: McpTransport::Http,
            url: format!("http://{addr}/mcp"),
            bearer_token: "test-mcp-token".into(),
            search_tool: "search_kb".into(),
            ..McpBrainSettings::default()
        };
        let rendered = {
            let connector = McpConnector::connect(&settings).unwrap();
            retrieve(&connector, "starter pricing").unwrap()
        };
        server.join().unwrap();

        assert_eq!(request_count.load(Ordering::Relaxed), 4);
        assert!(rendered.contains("Selected brain: MCP server."));
        assert!(rendered.contains("HTTP MCP excerpt: Starter is $19/mo."));
    }

    #[test]
    fn stdio_mcp_connector_runs_real_node_server_and_cleans_up() {
        let node_available = Command::new("node")
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !node_available {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mini-mcp.cjs");
        std::fs::write(
            &script,
            r#"
const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0',
      id: msg.id,
      result: {
        protocolVersion: '2025-03-26',
        capabilities: { tools: {} },
        serverInfo: { name: 'smoke-mcp', version: '1.0.0' }
      }
    }) + '\n');
  } else if (msg.method === 'tools/call') {
    const q = (msg.params && msg.params.arguments && msg.params.arguments.query) || '';
    const token = process.env.SMOKE_MCP_TOKEN || '';
    const leaked = process.env.OPENAI_API_KEY || '';
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0',
      id: msg.id,
      result: {
        content: [{
          type: 'text',
          text: JSON.stringify({
            items: [{
              id: 'doc-pricing',
              title: 'Live Pricing',
              revision: '7',
              body: `Query=${q};Token=${token};Leaked=${leaked}`
            }]
          })
        }]
      }
    }) + '\n');
  }
});
"#,
        )
        .unwrap();

        let mut settings = McpBrainSettings {
            transport: McpTransport::Stdio,
            command: "node".into(),
            args: vec![script.to_string_lossy().into_owned()],
            search_tool: "search_docs".into(),
            ..McpBrainSettings::default()
        };
        settings
            .env
            .insert("SMOKE_MCP_TOKEN".into(), "ok-token".into());

        let connector = McpConnector::connect(&settings).unwrap();
        let rendered = retrieve(&connector, "pricing").unwrap();
        assert!(rendered.contains("Selected brain: MCP server."));
        assert!(rendered.contains("title=\"Live Pricing\" revision=7"));
        assert!(rendered.contains("Query=pricing;Token=ok-token;Leaked="));
        assert!(!rendered.contains("sk-"));
    }
}
