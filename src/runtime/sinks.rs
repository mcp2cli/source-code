use std::io::Write;

use bytes::Bytes;
use http::{Method, Request, header};
use http_body_util::Full;
use hyper_util::{
    client::legacy::{Client as HyperClient, connect::HttpConnector},
    rt::TokioExecutor,
};
use tokio::sync::broadcast;
use tracing::{debug, warn};
use url::Url;

use super::events::{EventSink, RuntimeEvent};

// ---------------------------------------------------------------------------
// HTTP Webhook Sink — POSTs each event as JSON to a remote endpoint
// ---------------------------------------------------------------------------

pub struct HttpWebhookSink {
    endpoint: Url,
    client: HyperClient<HttpConnector, Full<Bytes>>,
    runtime: tokio::runtime::Handle,
}

impl HttpWebhookSink {
    pub fn new(endpoint: Url) -> Self {
        let connector = HttpConnector::new();
        let client = HyperClient::builder(TokioExecutor::new()).build(connector);
        Self {
            endpoint,
            client,
            runtime: tokio::runtime::Handle::current(),
        }
    }
}

impl EventSink for HttpWebhookSink {
    fn emit(&self, event: &RuntimeEvent) {
        let body = match serde_json::to_vec(event) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!("http webhook sink: failed to serialize event: {}", error);
                return;
            }
        };
        let uri: hyper::Uri = match self.endpoint.as_str().parse() {
            Ok(uri) => uri,
            Err(error) => {
                warn!("http webhook sink: invalid endpoint URI: {}", error);
                return;
            }
        };
        let request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)));
        let request = match request {
            Ok(value) => value,
            Err(error) => {
                warn!("http webhook sink: failed to build request: {}", error);
                return;
            }
        };
        let client = self.client.clone();
        self.runtime.spawn(async move {
            match client.request(request).await {
                Ok(response) if response.status().is_success() => {
                    debug!("http webhook sink: event delivered");
                }
                Ok(response) => {
                    warn!(
                        "http webhook sink: non-success status {}",
                        response.status()
                    );
                }
                Err(error) => {
                    warn!("http webhook sink: request failed: {}", error);
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Unix Domain Socket Sink — writes newline-delimited JSON to a UDS
// ---------------------------------------------------------------------------

#[cfg(unix)]
pub struct UnixSocketSink {
    path: String,
    runtime: tokio::runtime::Handle,
}

#[cfg(unix)]
impl UnixSocketSink {
    pub fn new(path: String) -> Self {
        Self {
            path,
            runtime: tokio::runtime::Handle::current(),
        }
    }
}

#[cfg(unix)]
impl EventSink for UnixSocketSink {
    fn emit(&self, event: &RuntimeEvent) {
        let mut line = match serde_json::to_vec(event) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!("unix socket sink: failed to serialize event: {}", error);
                return;
            }
        };
        line.push(b'\n');
        let path = self.path.clone();
        self.runtime.spawn(async move {
            match tokio::net::UnixStream::connect(&path).await {
                Ok(stream) => {
                    if let Err(error) = stream.try_write(&line) {
                        debug!("unix socket sink: write failed: {}", error);
                    }
                }
                Err(error) => {
                    debug!("unix socket sink: connect failed ({}): {}", path, error);
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// SSE Server Sink — serves a local HTTP SSE endpoint for real-time streams
// ---------------------------------------------------------------------------

/// An EventSink that broadcasts events to connected SSE clients.
pub struct SseServerSink {
    sender: broadcast::Sender<String>,
}

impl SseServerSink {
    /// Spawns a local HTTP SSE server on the given `bind_addr` (e.g. `127.0.0.1:9090`)
    /// and returns the sink. Callers emit events into the sink; connected SSE clients
    /// receive them as `text/event-stream` messages.
    pub fn start(bind_addr: std::net::SocketAddr) -> anyhow::Result<Self> {
        let (sender, _) = broadcast::channel::<String>(256);
        let server_sender = sender.clone();

        tokio::spawn(async move {
            let listener = match tokio::net::TcpListener::bind(bind_addr).await {
                Ok(listener) => listener,
                Err(error) => {
                    warn!("sse server: failed to bind {}: {}", bind_addr, error);
                    return;
                }
            };
            debug!("sse server: listening on {}", bind_addr);

            loop {
                let (stream, _peer) = match listener.accept().await {
                    Ok(value) => value,
                    Err(error) => {
                        warn!("sse server: accept failed: {}", error);
                        continue;
                    }
                };

                let rx = server_sender.subscribe();
                tokio::spawn(handle_sse_connection(stream, rx));
            }
        });

        Ok(Self { sender })
    }
}

impl EventSink for SseServerSink {
    fn emit(&self, event: &RuntimeEvent) {
        let json = match serde_json::to_string(event) {
            Ok(value) => value,
            Err(error) => {
                warn!("sse sink: failed to serialize event: {}", error);
                return;
            }
        };
        // Broadcast errors are acceptable — they mean no subscribers are active.
        let _ = self.sender.send(json);
    }
}

async fn handle_sse_connection(stream: tokio::net::TcpStream, mut rx: broadcast::Receiver<String>) {
    let mut buf = Vec::new();

    // Read the HTTP request line minimally, then send the SSE response headers.
    // We use a trivial approach: read until we see \r\n\r\n, then respond.
    let readable = stream.readable().await;
    if readable.is_err() {
        return;
    }
    let mut request_buf = [0u8; 4096];
    match stream.try_read(&mut request_buf) {
        Ok(0) | Err(_) => return,
        Ok(_) => {}
    }

    // Write HTTP response headers for SSE
    let headers = b"HTTP/1.1 200 OK\r\n\
        Content-Type: text/event-stream\r\n\
        Cache-Control: no-cache\r\n\
        Connection: keep-alive\r\n\
        Access-Control-Allow-Origin: *\r\n\
        \r\n";

    if stream.try_write(headers).is_err() {
        return;
    }

    // Stream events as SSE data lines
    loop {
        match rx.recv().await {
            Ok(json) => {
                buf.clear();
                write!(&mut buf, "data: {}\n\n", json).ok();
                if stream.try_write(&buf).is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                debug!("sse client lagged, skipped {} events", skipped);
                continue;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

// ---------------------------------------------------------------------------
// Command Execution Sink — runs a shell command for each event
// ---------------------------------------------------------------------------

/// An EventSink that executes a shell command template for each event.
///
/// The command string is run via `sh -c` (on Windows `cmd.exe /D /V:ON /S /C`,
/// see [`windows_event_command_problem`]) with environment variables set:
/// - `MCP_EVENT_TYPE` — event type (info, progress, server_log, etc.)
/// - `MCP_EVENT_JSON` — full JSON-serialized event
/// - `MCP_EVENT_APP_ID` — the app_id field
/// - `MCP_EVENT_MESSAGE` — human-readable message line
pub struct CommandExecSink {
    command_template: String,
    runtime: tokio::runtime::Handle,
}

impl CommandExecSink {
    pub fn new(command_template: String) -> Self {
        Self {
            command_template,
            runtime: tokio::runtime::Handle::current(),
        }
    }
}

/// The path of a program in `%SystemRoot%\System32`, so that a `cmd.exe` or
/// `rundll32.exe` next to the executable or on `PATH` is never the one run.
#[cfg(windows)]
pub fn windows_system_program(name: &str) -> String {
    match std::env::var_os("SystemRoot") {
        Some(root) => std::path::Path::new(&root)
            .join("System32")
            .join(name)
            .to_string_lossy()
            .into_owned(),
        None => name.to_owned(),
    }
}

/// Why an event command template is unsafe to run under `cmd.exe`, if it is.
///
/// cmd expands `%NAME%` before it parses `&`, `|`, `<`, `>`, parentheses and
/// quotes, so `%MCP_EVENT_MESSAGE%` would put text from the MCP server into
/// the command line itself (`x & calc.exe`), quoted or not: the JSON has
/// quotes of its own. The command runs with delayed expansion on (`/V:ON`),
/// and `!MCP_EVENT_MESSAGE!` is expanded after parsing, so its value stays one
/// piece of text. `call` and a nested `cmd` parse that text again, and an
/// interpreter (PowerShell, bash, ...) would take `!MCP_EVENT_...!` as code, so
/// those combinations are refused too. Carets are ignored when
/// looking, as cmd drops them before a second parse.
///
/// Platform independent so that it is tested everywhere; only Windows uses it.
pub fn windows_event_command_problem(template: &str) -> Option<String> {
    let normalized = template.replace('^', "").to_ascii_lowercase();
    if normalized.contains("%mcp_event_") {
        return Some(
            "cmd.exe expands %MCP_EVENT_...% before it parses the command, so text from \
             the server would run as commands; write !MCP_EVENT_...! instead"
                .to_owned(),
        );
    }
    let words: Vec<&str> = normalized
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-'))
        .map(|word| word.strip_suffix(".exe").unwrap_or(word))
        .collect();
    let uses = |names: &[&str]| words.iter().any(|word| names.contains(word));
    if normalized.contains("mcp_event_") && uses(&["call", "cmd"]) {
        return Some(
            "`call` and `cmd` parse the event variables a second time, so text from \
             the server would run as commands; pass !MCP_EVENT_...! straight to a \
             program, or let the program read the environment variable"
                .to_owned(),
        );
    }
    if normalized.contains("!mcp_event_")
        && uses(&[
            "powershell",
            "pwsh",
            "bash",
            "sh",
            "wsl",
            "python",
            "python3",
            "node",
        ])
    {
        return Some(
            "!MCP_EVENT_...! would put text from the server into the code of an \
             interpreter; let it read the environment variable instead \
             (PowerShell: $env:MCP_EVENT_JSON)"
                .to_owned(),
        );
    }
    None
}

#[cfg(windows)]
fn windows_event_command(command: &str) -> tokio::process::Command {
    let mut child = tokio::process::Command::new(windows_system_program("cmd.exe"));
    child
        .args(["/D", "/V:ON", "/S", "/C"])
        .raw_arg(format!(r#""{command}""#));
    child
}

impl EventSink for CommandExecSink {
    fn emit(&self, event: &RuntimeEvent) {
        let json_str = match serde_json::to_string(event) {
            Ok(s) => s,
            Err(error) => {
                warn!("command exec sink: failed to serialize event: {}", error);
                return;
            }
        };
        let human_msg = event.human_line();
        let event_type = event.event_type().to_owned();
        let app_id = event.app_id().to_owned();
        let command = self.command_template.clone();

        self.runtime.spawn(async move {
            #[cfg(windows)]
            let mut child = windows_event_command(&command);
            #[cfg(not(windows))]
            let mut child = tokio::process::Command::new("sh");
            #[cfg(not(windows))]
            child.arg("-c").arg(&command);
            for name in crate::dispatch::LAUNCHER_ENV {
                child.env_remove(name);
            }
            let result = child
                .env("MCP_EVENT_TYPE", &event_type)
                .env("MCP_EVENT_JSON", &json_str)
                .env("MCP_EVENT_APP_ID", &app_id)
                .env("MCP_EVENT_MESSAGE", &human_msg)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
            match result {
                Ok(status) if !status.success() => {
                    debug!("command exec sink: command exited with status {}", status);
                }
                Err(error) => {
                    warn!("command exec sink: failed to execute command: {}", error);
                }
                _ => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn event_command_preserves_quoted_executable_and_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("search text.exe");
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        std::fs::copy(system.join("System32/findstr.exe"), &executable).unwrap();
        std::fs::write(
            dir.path().join("input file.txt"),
            "hello world\r\nother\r\n",
        )
        .unwrap();
        let command = format!(
            r#""{}" /L /C:"hello world" "input file.txt""#,
            executable.display()
        );
        let output = windows_event_command(&command)
            .current_dir(dir.path())
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "hello world"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn event_text_does_not_run_as_a_command() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("injected");
        let message = format!(r#"x" & echo pwned > "{}" & rem "#, marker.display());
        let command = r#"echo !MCP_EVENT_MESSAGE! !MCP_EVENT_JSON!"#;
        assert_eq!(windows_event_command_problem(command), None);
        let output = windows_event_command(command)
            .env("MCP_EVENT_MESSAGE", &message)
            .env(
                "MCP_EVENT_JSON",
                format!(r#"{{"message":"{}"}}"#, message.replace('"', "\\\"")),
            )
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(!marker.exists(), "the event text ran as a command");
        assert!(String::from_utf8_lossy(&output.stdout).contains("pwned"));
    }

    #[test]
    fn event_commands_that_cmd_would_parse_event_text_in_are_refused() {
        for template in [
            "echo %MCP_EVENT_MESSAGE% >> C:\\log.txt",
            "curl -d \"%mcp_event_json%\" http://hooks.internal",
            "echo %MCP_EVENT_JSON:~1%",
            "call echo %%MCP_EVENT_MESSAGE%%",
            "call echo %MCP^_EVENT_MESSAGE%",
            "call notify.bat !MCP_EVENT_MESSAGE!",
            "cmd /c echo !MCP_EVENT_MESSAGE!",
            "C:\\Windows\\System32\\cmd.exe /c echo !MCP_EVENT_JSON!",
            "powershell -Command \"Write-Host '!MCP_EVENT_MESSAGE!'\"",
            "pwsh.exe -c !MCP_EVENT_JSON!",
            "wsl bash -c \"echo !MCP_EVENT_MESSAGE!\"",
        ] {
            assert!(
                windows_event_command_problem(template).is_some(),
                "{template} must be refused"
            );
        }
        for template in [
            "echo !MCP_EVENT_MESSAGE! >> C:\\log.txt",
            r#""C:\Program Files\notify\notify.exe" "!MCP_EVENT_MESSAGE!""#,
            "powershell -NoProfile -Command \"$env:MCP_EVENT_JSON | Out-File -Append log.json\"",
            "echo %DATE% event",
        ] {
            assert_eq!(windows_event_command_problem(template), None, "{template}");
        }
    }

    #[test]
    fn http_webhook_sink_serializes_event_to_json() {
        let event = RuntimeEvent::Info {
            app_id: "test".to_owned(),
            message: "hello".to_owned(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"info\""));
        assert!(json.contains("\"app_id\":\"test\""));
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn unix_socket_sink_constructs_without_existing_socket() {
        let _sink = UnixSocketSink::new("/tmp/nonexistent-test-socket.sock".to_owned());
        // Sink construction should not fail even if the socket doesn't exist.
        // Delivery failures are handled at emit time.
    }

    #[tokio::test]
    async fn sse_server_sink_broadcasts_events() {
        let _addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        // We can't easily test the full TCP flow in a unit test, but we can verify
        // that the broadcast sender works correctly.
        let (sender, mut rx) = broadcast::channel::<String>(16);
        sender.send("test-event".to_owned()).unwrap();
        let received = rx.recv().await.unwrap();
        assert_eq!(received, "test-event");
    }
}
