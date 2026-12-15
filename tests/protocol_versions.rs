//! Dual-protocol-version integration tests.
//!
//! mcp2cli speaks two MCP revisions: 2025-11-25 (legacy, initialize
//! handshake) and 2026-07-28 (modern, stateless per-request `_meta`).
//! These tests drive the real binary against hermetic fake stdio servers
//! (tests/fixtures/fake_modern_stdio.py / fake_legacy_stdio.py) covering
//! era negotiation, the legacy fallback, MRTR retries, the tasks
//! extension, subscriptions/listen, and the removed-method shims.

mod support;

use predicates::prelude::*;
use support::{TestFixture, mcp2cli_with_config, python_command};

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn python3_available() -> bool {
    std::process::Command::new(python_command())
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

macro_rules! require_python {
    () => {
        if !python3_available() {
            // Under Bazel the interpreter is declared, so a skip would hide a fault.
            assert!(
                std::env::var_os("MCP2CLI_TEST_PYTHON").is_none(),
                "the hermetic Python from Bazel does not run"
            );
            eprintln!("skipping: python3 not available");
            return;
        }
    };
}

fn prime_inventory(fixture: &TestFixture, name: &str, config: &std::path::Path) {
    mcp2cli_with_config(fixture, name, config)
        .arg("discover")
        .arg("capabilities")
        .timeout(TIMEOUT)
        .assert()
        .success();
}

/// Select `name` as the active config so dynamic-surface commands
/// (`ping`, `log`, `subscribe`, …) can run as plain `mcp2cli <cmd>` —
/// the dynamic CLI is reached via alias/active-config dispatch, not the
/// explicit `--config` form.
fn activate_config(fixture: &TestFixture, name: &str) {
    let host_dir = fixture.data_dir().join("host");
    std::fs::create_dir_all(&host_dir).expect("host dir should be created");
    std::fs::write(
        host_dir.join("active-config.json"),
        format!("{{\"config_name\":\"{}\"}}", name),
    )
    .expect("active config should be written");
}

// ---------------------------------------------------------------------------
// Era negotiation
// ---------------------------------------------------------------------------

#[test]
fn modern_server_negotiates_2026_07_28_via_discover() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);

    mcp2cli_with_config(&fixture, "modern", &config)
        .arg("discover")
        .arg("capabilities")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("echo"));

    // Doctor reflects the negotiated stateless revision.
    mcp2cli_with_config(&fixture, "modern", &config)
        .arg("doctor")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("2026-07-28"))
        .stdout(predicate::str::contains("stateless"));
}

#[test]
fn tool_timeout_property_takes_the_tool_flag() {
    // Regression (#25): `--timeout` on a tool with a `timeout` property
    // panicked (exit 101) instead of sending the value to the tool.
    require_python!();
    let fixture = TestFixture::new();
    fixture.write_fake_stdio_config("legacy", "fake_legacy_stdio.py", None);
    // The named config, as a user runs it (the dynamic surface has no --config).
    let named = || {
        let mut cmd = assert_cmd::Command::cargo_bin("mcp2cli").expect("binary should be built");
        cmd.env("MCP2CLI_CONFIG_DIR", fixture.config_dir())
            .env("MCP2CLI_DATA_DIR", fixture.data_dir())
            .env("MCP2CLI_TELEMETRY", "off")
            .arg("legacy");
        cmd
    };

    named()
        .args(["wait", "--timeout", "60000"])
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains(r#"wait args: {"timeout": 60000}"#));

    // The operation timeout still works before the command name.
    named()
        .args(["--timeout", "30", "wait", "--timeout=5"])
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains(r#"wait args: {"timeout": 5}"#));
}

#[test]
fn legacy_server_triggers_initialize_fallback() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("legacy", "fake_legacy_stdio.py", None);

    mcp2cli_with_config(&fixture, "legacy", &config)
        .arg("discover")
        .arg("capabilities")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("echo"));

    mcp2cli_with_config(&fixture, "legacy", &config)
        .arg("doctor")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("2025-11-25"));
}

#[test]
fn pinning_modern_against_legacy_server_fails_without_fallback() {
    require_python!();
    let fixture = TestFixture::new();
    let config =
        fixture.write_fake_stdio_config("pinned", "fake_legacy_stdio.py", Some("2026-07-28"));

    mcp2cli_with_config(&fixture, "pinned", &config)
        .arg("discover")
        .arg("capabilities")
        .timeout(TIMEOUT)
        .assert()
        .failure()
        .stderr(predicate::str::contains("2026-07-28"));
}

#[test]
fn pinning_legacy_skips_the_probe_entirely() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config(
        "pinned-legacy",
        "fake_legacy_stdio.py",
        Some("2025-11-25"),
    );

    mcp2cli_with_config(&fixture, "pinned-legacy", &config)
        .arg("invoke")
        .arg("--capability")
        .arg("echo")
        .arg("--arg")
        .arg("message=direct-legacy")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("legacy echo: direct-legacy"));
}

// ---------------------------------------------------------------------------
// Modern request flow
// ---------------------------------------------------------------------------

#[test]
fn modern_tool_call_round_trips() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);

    mcp2cli_with_config(&fixture, "modern", &config)
        .arg("invoke")
        .arg("--capability")
        .arg("echo")
        .arg("--arg")
        .arg("message=stateless-hello")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("echo: stateless-hello"));
}

#[test]
fn modern_mrtr_retry_echoes_request_state() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);

    // `guarded` answers the first attempt with resultType input_required
    // (requestState only); the client must retry with the state echoed.
    mcp2cli_with_config(&fixture, "modern", &config)
        .arg("invoke")
        .arg("--capability")
        .arg("guarded")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("guarded completed after retry"));
}

#[test]
fn modern_task_result_is_polled_to_completion() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);

    // `slow` returns resultType task; the client polls tasks/get until the
    // terminal state and surfaces the embedded result transparently.
    mcp2cli_with_config(&fixture, "modern", &config)
        .arg("invoke")
        .arg("--capability")
        .arg("slow")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("slow task finished"));
}

#[test]
fn modern_ping_uses_server_discover() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);
    prime_inventory(&fixture, "modern", &config);
    activate_config(&fixture, "modern");

    support::mcp2cli_cmd(&fixture)
        .arg("ping")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("pong ("));
}

#[test]
fn modern_read_resource_round_trips() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);

    mcp2cli_with_config(&fixture, "modern", &config)
        .arg("read")
        .arg("--uri")
        .arg("fake://doc")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("fake modern resource body"));
}

// ---------------------------------------------------------------------------
// Removed methods (logging/setLevel, resources/unsubscribe) and
// subscriptions/listen
// ---------------------------------------------------------------------------

#[test]
fn modern_log_level_is_stored_and_injected_per_request() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);

    prime_inventory(&fixture, "modern", &config);
    activate_config(&fixture, "modern");

    // logging/setLevel no longer exists — the level resolves locally
    // (the summary explains the per-request _meta delivery)...
    support::mcp2cli_cmd(&fixture)
        .arg("--json")
        .arg("log")
        .arg("debug")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("io.modelcontextprotocol/logLevel"));

    // ...and subsequent requests carry it in _meta (the fake echo tool
    // appends the received logLevel to its reply).
    mcp2cli_with_config(&fixture, "modern", &config)
        .arg("invoke")
        .arg("--capability")
        .arg("echo")
        .arg("--arg")
        .arg("message=with-level")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("[logLevel=debug]"));
}

#[test]
fn legacy_log_level_still_calls_logging_set_level() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("legacy", "fake_legacy_stdio.py", None);
    prime_inventory(&fixture, "legacy", &config);
    activate_config(&fixture, "legacy");

    support::mcp2cli_cmd(&fixture)
        .arg("--json")
        .arg("log")
        .arg("warning")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("logging level set to 'warning'"));
}

#[test]
fn modern_subscribe_is_acknowledged_via_subscriptions_listen() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);
    prime_inventory(&fixture, "modern", &config);
    activate_config(&fixture, "modern");

    support::mcp2cli_cmd(&fixture)
        .arg("--json")
        .arg("subscribe")
        .arg("fake://doc")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "acknowledged resource subscription",
        ));
}

#[test]
fn modern_unsubscribe_resolves_locally() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);
    prime_inventory(&fixture, "modern", &config);
    activate_config(&fixture, "modern");

    support::mcp2cli_cmd(&fixture)
        .arg("--json")
        .arg("unsubscribe")
        .arg("fake://doc")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("subscriptions/listen stream"));
}

// ---------------------------------------------------------------------------
// MCP 2026-07-28 final-revision behaviors
// ---------------------------------------------------------------------------

/// Prime + activate the modern fixture and return a dynamic-surface command.
fn modern_dynamic(fixture: &TestFixture) -> assert_cmd::Command {
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);
    prime_inventory(fixture, "modern", &config);
    activate_config(fixture, "modern");
    let mut cmd = support::mcp2cli_cmd(fixture);
    cmd.timeout(TIMEOUT);
    cmd
}

#[test]
fn final_discover_result_reads_server_info_from_meta() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .arg("doctor")
        .assert()
        .success()
        .stdout(predicate::str::contains("fake-modern-server 1.0.0"));
}

#[test]
fn tool_listing_follows_pagination_including_empty_cursor() {
    require_python!();
    let fixture = TestFixture::new();
    // Page 1 ends with nextCursor "" — a valid cursor — and page 2 holds
    // the rest of the tools.
    modern_dynamic(&fixture)
        .arg("ls")
        .arg("--tools")
        .assert()
        .success()
        .stdout(predicate::str::contains("echo"))
        .stdout(predicate::str::contains("meta-echo"))
        .stdout(predicate::str::contains("rogue"));
}

#[test]
fn resource_templates_are_discovered_via_templates_list() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .arg("ls")
        .arg("--resources")
        .assert()
        .success()
        .stdout(predicate::str::contains("fake://notes/{id}"));
}

#[test]
fn unassociated_server_requests_are_rejected_on_modern_sessions() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);
    mcp2cli_with_config(&fixture, "modern", &config)
        .arg("invoke")
        .arg("--capability")
        .arg("rogue")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains("answered with -32602"));
}

#[test]
fn trace_context_is_propagated_into_request_meta() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("modern", "fake_modern_stdio.py", None);
    mcp2cli_with_config(&fixture, "modern", &config)
        .env(
            "TRACEPARENT",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .env("TRACESTATE", "vendor=abc")
        .arg("invoke")
        .arg("--capability")
        .arg("meta-echo")
        .timeout(TIMEOUT)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"traceparent\": \"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01\"",
        ))
        .stdout(predicate::str::contains("\"tracestate\": \"vendor=abc\""))
        .stdout(predicate::str::contains("io.modelcontextprotocol/events"));
}

#[test]
fn watch_holds_a_listen_stream_and_prints_tagged_notifications() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .arg("watch")
        .arg("--tools")
        .arg("--limit")
        .arg("1")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "notifications/subscriptions/acknowledged",
        ))
        .stdout(predicate::str::contains("notifications/tools/list_changed"))
        // The untagged prompts notification belongs to no stream.
        .stdout(predicate::str::contains("prompts/list_changed").not());
}

// ---------------------------------------------------------------------------
// Skills extension (SEP-2640)
// ---------------------------------------------------------------------------

#[test]
fn skills_are_listed_shown_and_read_with_digest_verification() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .arg("skills")
        .arg("list")
        .assert()
        .success()
        .stdout(predicate::str::contains("refunds"))
        .stdout(predicate::str::contains(
            "skill://acme/billing/refunds/SKILL.md",
        ));

    support::mcp2cli_cmd(&fixture)
        .timeout(TIMEOUT)
        .args(["skills", "read", "refunds", "--file", "references/GUIDE.md"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Step 1."));
}

#[test]
fn skills_with_mismatched_content_are_refused() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .args(["skills", "read", "tampered"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("refusing unverified content"));
}

#[test]
fn skills_pull_materializes_under_the_server_label() {
    require_python!();
    let fixture = TestFixture::new();
    let out = fixture.dir.path().join("pulled");
    modern_dynamic(&fixture)
        .args(["skills", "pull", "refunds", "--out"])
        .arg(&out)
        .assert()
        .success();
    let guide = out.join("modern/skill/acme/billing/refunds/references/GUIDE.md");
    assert_eq!(
        std::fs::read_to_string(guide).expect("guide pulled"),
        "# Guide\nStep 1.\n"
    );
}

#[test]
fn skills_directory_read_is_gated_on_directory_read() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .args(["skills", "ls-dir", "skill://acme/billing/refunds"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "skill://acme/billing/refunds/references/",
        ));
}

// ---------------------------------------------------------------------------
// Events extension (SEP-3415)
// ---------------------------------------------------------------------------

#[test]
fn events_list_excludes_invalid_header_annotations() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .args(["events", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("email.received"))
        .stdout(predicate::str::contains("bad.header").not());
}

#[test]
fn events_poll_returns_events_and_the_next_cursor() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .args(["events", "poll", "email.received"])
        .assert()
        .success()
        .stdout(predicate::str::contains("next cursor c1"));
    support::mcp2cli_cmd(&fixture)
        .timeout(TIMEOUT)
        .args(["events", "poll", "email.received", "--cursor", "c1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("evt_1"));
}

#[test]
fn events_stream_delivers_push_events_and_closes_at_the_limit() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .args(["events", "stream", "email.received", "--limit", "2"])
        .assert()
        .success()
        .stdout(predicate::str::contains("evt_1"))
        .stdout(predicate::str::contains("evt_2"))
        .stdout(predicate::str::contains("evt_3").not())
        .stdout(predicate::str::contains("resume with --cursor c3"));
}

#[test]
fn events_webhook_subscribe_generates_a_standard_webhooks_secret() {
    require_python!();
    let fixture = TestFixture::new();
    modern_dynamic(&fixture)
        .args([
            "events",
            "subscribe",
            "email.received",
            "--callback-url",
            "https://hooks.example.com/x",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("sub_123"))
        .stdout(predicate::str::contains("secret: whsec_"));
}

#[test]
fn extensions_need_the_servers_declaration_on_legacy_servers() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("legacy", "fake_legacy_stdio.py", None);
    prime_inventory(&fixture, "legacy", &config);
    activate_config(&fixture, "legacy");
    support::mcp2cli_cmd(&fixture)
        .timeout(TIMEOUT)
        .args(["skills", "list"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "the server does not declare the io.modelcontextprotocol/skills extension",
        ));
}

#[test]
fn skills_work_on_a_legacy_server_that_declares_them() {
    require_python!();
    let fixture = TestFixture::new();
    let config = fixture.write_fake_stdio_config("legacy", "fake_legacy_stdio.py", None);
    prime_inventory(&fixture, "legacy", &config);
    activate_config(&fixture, "legacy");
    support::mcp2cli_cmd(&fixture)
        .timeout(TIMEOUT)
        .env("FAKE_LEGACY_SKILLS", "1")
        .args(["skills", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("skill://legacy/notes/SKILL.md"));
    // No skills/get on this server: the listing entry is used to verify.
    support::mcp2cli_cmd(&fixture)
        .timeout(TIMEOUT)
        .env("FAKE_LEGACY_SKILLS", "1")
        .args(["skills", "read", "notes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("# Notes"));
}
