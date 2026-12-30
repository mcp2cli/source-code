#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use tempfile::TempDir;

/// The interpreter for the fake Python MCP servers. Bazel passes a hermetic
/// one in MCP2CLI_TEST_PYTHON (a missing file is a failure, never a skip);
/// plain cargo uses python3 from PATH.
pub fn python_command() -> String {
    match std::env::var("MCP2CLI_TEST_PYTHON") {
        Ok(p) => Path::new(&p)
            .canonicalize()
            .expect("MCP2CLI_TEST_PYTHON should name an existing interpreter")
            .display()
            .to_string(),
        Err(_) if cfg!(windows) => "python".to_string(),
        Err(_) => "python3".to_string(),
    }
}

/// The reference MCP server for the stdio tests. Pinned, so a new upstream
/// release cannot change the tests.
const EVERYTHING_SERVER: &str = "@modelcontextprotocol/server-everything@2.4.1";

/// Entry point of the reference server, installed once per test process in
/// a private prefix (#27). With `npx <package>` every test re-resolved
/// "latest", and on a new upstream release npx reinstalled into the cache
/// folder that the parallel tests were running from; the servers then died
/// and the client saw "Broken pipe".
pub fn everything_server() -> &'static Path {
    static ENTRY: OnceLock<PathBuf> = OnceLock::new();
    ENTRY.get_or_init(|| {
        let prefix =
            std::env::temp_dir().join(format!("mcp2cli-test-server.{}", std::process::id()));
        let status = Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" })
            .args([
                "install",
                "--no-audit",
                "--no-fund",
                "--loglevel=error",
                "--prefix",
            ])
            .arg(&prefix)
            .arg(EVERYTHING_SERVER)
            .status()
            .expect("npm should start (the stdio tests need node and npm on PATH)");
        assert!(status.success(), "npm install {EVERYTHING_SERVER} failed");
        let entry =
            prefix.join("node_modules/@modelcontextprotocol/server-everything/dist/index.js");
        assert!(entry.is_file(), "{} is missing", entry.display());
        entry
    })
}

/// Isolated test fixture with dedicated config and data directories.
pub struct TestFixture {
    pub dir: TempDir,
}

impl TestFixture {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("mcp2cli-integ.")
            .tempdir()
            .expect("tempdir should be created");
        Self { dir }
    }

    pub fn config_dir(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    /// Write a stdio config YAML that points at server-everything.
    pub fn write_stdio_config(&self, name: &str) -> PathBuf {
        let config_dir = self.config_dir().join("configs");
        std::fs::create_dir_all(&config_dir).expect("config dir should be created");
        let path = config_dir.join(format!("{}.yaml", name));
        let yaml = format!(
            r#"schema_version: 1
app:
  profile: bridge
server:
  display_name: Integration Test Server ({name})
  transport: stdio
  stdio:
    command: node
    args:
      - '{server}'
    cwd: '{cwd}'
    env: {{}}
events:
  enable_stdio_events: false
"#,
            name = name,
            server = everything_server().display(),
            cwd = self.dir.path().display(),
        );
        std::fs::write(&path, yaml).expect("config should be written");
        path
    }

    /// Write a stdio config YAML that runs one of the fake Python MCP
    /// servers from tests/fixtures. `protocol_version` pins the MCP
    /// revision (`2026-07-28` / `2025-11-25`); `None` leaves the default
    /// `auto` negotiation in place.
    pub fn write_fake_stdio_config(
        &self,
        name: &str,
        fixture_script: &str,
        protocol_version: Option<&str>,
    ) -> PathBuf {
        // Absolute at run time: under Bazel CARGO_MANIFEST_DIR is "." (the
        // runfiles root), and the spawned server runs in another directory.
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .canonicalize()
            .expect("manifest dir should exist")
            .join("tests/fixtures")
            .join(fixture_script);
        let config_dir = self.config_dir().join("configs");
        std::fs::create_dir_all(&config_dir).expect("config dir should be created");
        let path = config_dir.join(format!("{}.yaml", name));
        let pin = protocol_version
            .map(|version| format!("  protocol_version: '{}'\n", version))
            .unwrap_or_default();
        let python = python_command();
        let yaml = format!(
            r#"schema_version: 1
app:
  profile: bridge
server:
  display_name: Fake Python Server ({name})
  transport: stdio
{pin}  stdio:
    command: '{python}'
    args:
      - '{script}'
events:
  enable_stdio_events: false
"#,
            name = name,
            pin = pin,
            python = python,
            script = script.display(),
        );
        std::fs::write(&path, yaml).expect("config should be written");
        path
    }

    /// Write a demo config YAML that uses the demo.invalid endpoint.
    pub fn write_demo_config(&self, name: &str) -> PathBuf {
        let config_dir = self.config_dir().join("configs");
        std::fs::create_dir_all(&config_dir).expect("config dir should be created");
        let path = config_dir.join(format!("{}.yaml", name));
        let yaml = format!(
            r#"schema_version: 1
app:
  profile: bridge
server:
  display_name: Demo Test Server ({name})
  transport: streamable_http
  endpoint: https://demo.invalid/mcp
events:
  enable_stdio_events: false
"#,
            name = name,
        );
        std::fs::write(&path, yaml).expect("config should be written");
        path
    }
}

/// Build an `assert_cmd::Command` for the mcp2cli binary with the fixture's
/// environment variables for isolated config/data directories.
pub fn mcp2cli_cmd(fixture: &TestFixture) -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::cargo_bin("mcp2cli").expect("binary should be built");
    cmd.env("MCP2CLI_CONFIG_DIR", fixture.config_dir());
    cmd.env("MCP2CLI_DATA_DIR", fixture.data_dir());
    // Integration tests must never make real network calls to production
    // telemetry infrastructure — the endpoint is now genuinely live and
    // reachable, so without this every test invocation would attempt a
    // real HTTP round trip, adding latency and flakiness unrelated to
    // what the test is actually verifying.
    cmd.env("MCP2CLI_TELEMETRY", "off");
    cmd
}

/// Build an `assert_cmd::Command` for the mcp2cli binary, invoked with an
/// explicit `--config` path and a config name (used as the first argv token
/// to simulate link-name invocation).
pub fn mcp2cli_with_config(
    fixture: &TestFixture,
    config_name: &str,
    config_path: &Path,
) -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::cargo_bin("mcp2cli").expect("binary should be built");
    cmd.env("MCP2CLI_CONFIG_DIR", fixture.config_dir());
    cmd.env("MCP2CLI_DATA_DIR", fixture.data_dir());
    cmd.env("MCP2CLI_TELEMETRY", "off");
    cmd.arg(config_name);
    cmd.arg("--config");
    cmd.arg(config_path);
    cmd
}
