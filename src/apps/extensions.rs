//! Built-in commands for official MCP extensions and long-lived streams.
//!
//! - **Skills** (`io.modelcontextprotocol/skills`, SEP-2640) — `skills
//!   list|show|read|pull|ls-dir`. Skill files are ordinary resources; every
//!   file fetched for a skill is verified against the manifest's `size` and
//!   SHA-256 `digest`, and a `SKILL.md`'s frontmatter is compared with the
//!   entry's, as the extension requires of hosts.
//! - **Events** (`io.modelcontextprotocol/events`, SEP-3415) — `events
//!   list|poll|stream|subscribe|unsubscribe`, covering all three delivery
//!   modes (poll, push over a long-lived `events/stream`, webhook).
//! - **watch** — holds a `subscriptions/listen` stream open (MCP
//!   2026-07-28) and prints list-changed / resource-updated notifications as
//!   they arrive, instead of the one-shot acknowledgement `subscribe` gives.
//!
//! All of these require an MCP 2026-07-28 server; the extensions are only
//! used once the server has declared them in `server/discover`.

use std::{collections::BTreeMap, io::Write, time::Duration};

use anyhow::{Result, anyhow};
use base64::Engine;
use clap::{Arg, ArgAction, ArgMatches};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    apps::AppContext,
    mcp::{
        client::{StreamRequest, validate_header_annotations},
        model::{McpOperation, McpOperationResult},
        protocol::{
            ERROR_INVALID_PARAMS, EVENTS_EXTENSION_ID, SKILLS_EXTENSION_ID, rpc_error_code,
        },
    },
    output::CommandOutput,
    runtime::RuntimeEvent,
};

/// Page cap for extension list methods (mirrors core list pagination).
const MAX_PAGES: usize = 100;
/// Per-skill limits every conforming host must support (SEP-2640).
const SKILL_MAX_RESOURCES: usize = 512;
const SKILL_MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
/// Floor for `events poll --watch` intervals (SEP-3415 suggests 1000 ms).
const DEFAULT_POLL_FLOOR_MS: u64 = 1_000;

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum SkillsCommand {
    List,
    Show {
        skill: String,
    },
    Read {
        skill: String,
        file: Option<String>,
    },
    Pull {
        skill: String,
        out: String,
        allow_dynamic: bool,
    },
    ListDirectory {
        uri: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum EventsCommand {
    List,
    Poll {
        name: String,
        arguments: Value,
        cursor: Option<String>,
        max_events: Option<u64>,
        max_age_ms: Option<u64>,
        watch: bool,
        min_interval_ms: u64,
    },
    Stream {
        name: String,
        arguments: Value,
        cursor: Option<String>,
        max_age_ms: Option<u64>,
        heartbeat_ms: Option<u64>,
        limit: Option<u64>,
    },
    Subscribe {
        name: String,
        arguments: Value,
        url: String,
        secret: Option<String>,
        cursor: Option<String>,
        ttl_ms: Option<u64>,
        no_expiry: bool,
    },
    Unsubscribe {
        name: String,
        arguments: Value,
        url: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct WatchCommand {
    pub tools: bool,
    pub resources: bool,
    pub prompts: bool,
    pub events: bool,
    pub resource_uris: Vec<String>,
    pub task_ids: Vec<String>,
    pub limit: Option<u64>,
}

// ---------------------------------------------------------------------------
// clap definitions
// ---------------------------------------------------------------------------

fn skill_arg() -> Arg {
    Arg::new("skill")
        .required(true)
        .help("Skill name (as listed) or the URI of its SKILL.md")
}

pub fn skills_command() -> clap::Command {
    clap::Command::new("skills")
        .about("Agent Skills served by the server (MCP Skills extension)")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(clap::Command::new("list").about("List the skills the server publishes"))
        .subcommand(
            clap::Command::new("show")
                .about("Show a skill's frontmatter and file manifest (skills/get)")
                .arg(skill_arg()),
        )
        .subcommand(
            clap::Command::new("read")
                .about("Print a skill's SKILL.md (or one of its files), verified against its digest")
                .arg(skill_arg())
                .arg(
                    Arg::new("file")
                        .long("file")
                        .value_name("PATH")
                        .help("File relative to the skill root, e.g. references/GUIDE.md"),
                ),
        )
        .subcommand(
            clap::Command::new("pull")
                .about("Download every file of a skill, verifying each digest")
                .arg(skill_arg())
                .arg(
                    Arg::new("out")
                        .long("out")
                        .value_name("DIR")
                        .default_value("skills")
                        .help("Directory to write into (files land under <DIR>/<config>/...)"),
                )
                .arg(
                    Arg::new("allow-dynamic")
                        .long("allow-dynamic")
                        .action(ArgAction::SetTrue)
                        .help("Also pull skills whose content cannot be verified (resources: \"dynamic\")"),
                ),
        )
        .subcommand(
            clap::Command::new("ls-dir")
                .about("List a directory resource's children (resources/directory/read)")
                .arg(Arg::new("uri").required(true).help("Directory resource URI")),
        )
}

fn arguments_args(command: clap::Command) -> clap::Command {
    command
        .arg(
            Arg::new("arg")
                .long("arg")
                .short('a')
                .value_name("KEY=VALUE")
                .action(ArgAction::Append)
                .help("Subscription argument (VALUE parsed as JSON when valid)"),
        )
        .arg(
            Arg::new("args-json")
                .long("args-json")
                .value_name("JSON")
                .help("Subscription arguments as one JSON object"),
        )
}

pub fn events_command() -> clap::Command {
    let name = || Arg::new("name").required(true).help("Event type name");
    clap::Command::new("events")
        .about("Server events: poll, push stream, or webhook (MCP Events extension)")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(clap::Command::new("list").about("List the event types the server offers"))
        .subcommand(arguments_args(
            clap::Command::new("poll")
                .about("Poll for events (one poll, or keep polling with --watch)")
                .arg(name())
                .arg(Arg::new("cursor").long("cursor").help("Resume from this cursor"))
                .arg(
                    Arg::new("max-events")
                        .long("max-events")
                        .value_parser(clap::value_parser!(u64))
                        .help("Cap events per poll"),
                )
                .arg(
                    Arg::new("max-age-ms")
                        .long("max-age-ms")
                        .value_parser(clap::value_parser!(u64))
                        .help("Do not replay events older than this"),
                )
                .arg(
                    Arg::new("watch")
                        .long("watch")
                        .action(ArgAction::SetTrue)
                        .help("Keep polling at the server's nextPollMs; print events as NDJSON"),
                )
                .arg(
                    Arg::new("min-interval-ms")
                        .long("min-interval-ms")
                        .value_parser(clap::value_parser!(u64))
                        .default_value("1000")
                        .help("Lowest poll interval honoured in --watch mode"),
                ),
        ))
        .subcommand(arguments_args(
            clap::Command::new("stream")
                .about("Open a push stream (events/stream); print events as NDJSON")
                .arg(name())
                .arg(Arg::new("cursor").long("cursor").help("Resume from this cursor"))
                .arg(
                    Arg::new("max-age-ms")
                        .long("max-age-ms")
                        .value_parser(clap::value_parser!(u64)),
                )
                .arg(
                    Arg::new("heartbeat-ms")
                        .long("heartbeat-ms")
                        .value_parser(clap::value_parser!(u64))
                        .help("Suggested heartbeat interval"),
                )
                .arg(
                    Arg::new("limit")
                        .long("limit")
                        .value_parser(clap::value_parser!(u64))
                        .help("Close the stream after this many events"),
                ),
        ))
        .subcommand(arguments_args(
            clap::Command::new("subscribe")
                .about("Register (or refresh) a webhook subscription (events/subscribe)")
                .arg(name())
                .arg(
                    Arg::new("url")
                        .long("callback-url")
                        .value_name("URL")
                        .required(true)
                        .help("HTTPS callback URL"),
                )
                .arg(Arg::new("secret").long("secret").help(
                    "Standard Webhooks secret (whsec_...); generated when omitted — reuse it on refresh",
                ))
                .arg(Arg::new("cursor").long("cursor").help("Last persisted cursor"))
                .arg(
                    Arg::new("ttl-ms")
                        .long("ttl-ms")
                        .value_parser(clap::value_parser!(u64))
                        .conflicts_with("no-expiry")
                        .help("Suggested subscription lifetime"),
                )
                .arg(
                    Arg::new("no-expiry")
                        .long("no-expiry")
                        .action(ArgAction::SetTrue)
                        .help("Ask for a subscription that never expires"),
                ),
        ))
        .subcommand(arguments_args(
            clap::Command::new("unsubscribe")
                .about("Remove a webhook subscription (events/unsubscribe)")
                .arg(name())
                .arg(
                    Arg::new("url")
                        .long("callback-url")
                        .value_name("URL")
                        .required(true)
                        .help("Callback URL"),
                ),
        ))
}

pub fn watch_command() -> clap::Command {
    clap::Command::new("watch")
        .about("Hold a subscriptions/listen stream open and print notifications (MCP 2026-07-28)")
        .arg(
            Arg::new("tools")
                .long("tools")
                .action(ArgAction::SetTrue)
                .help("Tool list changes"),
        )
        .arg(
            Arg::new("resources")
                .long("resources")
                .action(ArgAction::SetTrue)
                .help("Resource list changes"),
        )
        .arg(
            Arg::new("prompts")
                .long("prompts")
                .action(ArgAction::SetTrue)
                .help("Prompt list changes"),
        )
        .arg(
            Arg::new("events")
                .long("events")
                .action(ArgAction::SetTrue)
                .help("Event type list changes (Events extension)"),
        )
        .arg(
            Arg::new("resource")
                .long("resource")
                .value_name("URI")
                .action(ArgAction::Append)
                .help("Resource to watch for updates (repeatable)"),
        )
        .arg(
            Arg::new("task")
                .long("task")
                .value_name("TASK_ID")
                .action(ArgAction::Append)
                .help("Task to watch for status changes (Tasks extension, repeatable)"),
        )
        .arg(
            Arg::new("limit")
                .long("limit")
                .value_parser(clap::value_parser!(u64))
                .help("Stop after this many notifications"),
        )
}

fn parse_arguments(matches: &ArgMatches) -> Result<Value> {
    let mut arguments = match matches.get_one::<String>("args-json") {
        Some(raw) => match serde_json::from_str::<Value>(raw)? {
            Value::Object(map) => map,
            _ => return Err(anyhow!("--args-json must be a JSON object")),
        },
        None => Map::new(),
    };
    for pair in matches.get_many::<String>("arg").into_iter().flatten() {
        let (key, raw) = pair
            .split_once('=')
            .ok_or_else(|| anyhow!("--arg expects KEY=VALUE, got '{}'", pair))?;
        let value = serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!(raw));
        arguments.insert(key.to_owned(), value);
    }
    Ok(Value::Object(arguments))
}

fn required(matches: &ArgMatches, name: &str) -> Result<String> {
    matches
        .get_one::<String>(name)
        .cloned()
        .ok_or_else(|| anyhow!("missing <{}>", name))
}

pub fn parse_skills(matches: &ArgMatches) -> Result<SkillsCommand> {
    let (sub, m) = matches
        .subcommand()
        .ok_or_else(|| anyhow!("skills requires a subcommand"))?;
    Ok(match sub {
        "list" => SkillsCommand::List,
        "show" => SkillsCommand::Show {
            skill: required(m, "skill")?,
        },
        "read" => SkillsCommand::Read {
            skill: required(m, "skill")?,
            file: m.get_one::<String>("file").cloned(),
        },
        "pull" => SkillsCommand::Pull {
            skill: required(m, "skill")?,
            out: required(m, "out")?,
            allow_dynamic: m.get_flag("allow-dynamic"),
        },
        "ls-dir" => SkillsCommand::ListDirectory {
            uri: required(m, "uri")?,
        },
        other => return Err(anyhow!("unknown skills subcommand: {}", other)),
    })
}

pub fn parse_events(matches: &ArgMatches) -> Result<EventsCommand> {
    let (sub, m) = matches
        .subcommand()
        .ok_or_else(|| anyhow!("events requires a subcommand"))?;
    Ok(match sub {
        "list" => EventsCommand::List,
        "poll" => EventsCommand::Poll {
            name: required(m, "name")?,
            arguments: parse_arguments(m)?,
            cursor: m.get_one::<String>("cursor").cloned(),
            max_events: m.get_one::<u64>("max-events").copied(),
            max_age_ms: m.get_one::<u64>("max-age-ms").copied(),
            watch: m.get_flag("watch"),
            min_interval_ms: m
                .get_one::<u64>("min-interval-ms")
                .copied()
                .unwrap_or(DEFAULT_POLL_FLOOR_MS),
        },
        "stream" => EventsCommand::Stream {
            name: required(m, "name")?,
            arguments: parse_arguments(m)?,
            cursor: m.get_one::<String>("cursor").cloned(),
            max_age_ms: m.get_one::<u64>("max-age-ms").copied(),
            heartbeat_ms: m.get_one::<u64>("heartbeat-ms").copied(),
            limit: m.get_one::<u64>("limit").copied(),
        },
        "subscribe" => EventsCommand::Subscribe {
            name: required(m, "name")?,
            arguments: parse_arguments(m)?,
            url: required(m, "url")?,
            secret: m.get_one::<String>("secret").cloned(),
            cursor: m.get_one::<String>("cursor").cloned(),
            ttl_ms: m.get_one::<u64>("ttl-ms").copied(),
            no_expiry: m.get_flag("no-expiry"),
        },
        "unsubscribe" => EventsCommand::Unsubscribe {
            name: required(m, "name")?,
            arguments: parse_arguments(m)?,
            url: required(m, "url")?,
        },
        other => return Err(anyhow!("unknown events subcommand: {}", other)),
    })
}

pub fn parse_watch(matches: &ArgMatches) -> WatchCommand {
    let list = |name: &str| -> Vec<String> {
        matches
            .get_many::<String>(name)
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    };
    let mut command = WatchCommand {
        tools: matches.get_flag("tools"),
        resources: matches.get_flag("resources"),
        prompts: matches.get_flag("prompts"),
        events: matches.get_flag("events"),
        resource_uris: list("resource"),
        task_ids: list("task"),
        limit: matches.get_one::<u64>("limit").copied(),
    };
    // Nothing selected: watch every list.
    if !command.tools
        && !command.resources
        && !command.prompts
        && !command.events
        && command.resource_uris.is_empty()
        && command.task_ids.is_empty()
    {
        command.tools = true;
        command.resources = true;
        command.prompts = true;
    }
    command
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// The server's settings object for `extension`, after making sure the
/// connection is negotiated. Errors when the server does not declare it —
/// clients MUST NOT send extension methods to servers that have not.
async fn require_extension(context: &AppContext, extension: &str) -> Result<Value> {
    let client = &context.services.mcp_client;
    if client.negotiated_session().await.is_none() {
        // Any request negotiates; on modern servers ping is server/discover.
        let _ = context.perform(McpOperation::Ping).await;
    }
    let session = client.negotiated_session().await.ok_or_else(|| {
        anyhow!(
            "could not negotiate with the server to check for the {} extension",
            extension
        )
    })?;
    // Servers declare extensions in `capabilities.extensions` — from
    // `server/discover` on 2026-07-28, from `initialize` on 2025-11-25.
    session
        .server_capabilities
        .as_ref()
        .and_then(|caps| caps.extensions.get(extension))
        .cloned()
        .ok_or_else(|| {
            anyhow!(
                "the server does not declare the {} extension (MCP {})",
                extension,
                session.protocol_version
            )
        })
}

async fn extension_request(
    context: &AppContext,
    method: &str,
    params: Value,
    header_schema: Option<Value>,
) -> Result<Value> {
    match context
        .perform(McpOperation::ExtensionRequest {
            method: method.to_owned(),
            params,
            header_schema,
        })
        .await?
    {
        McpOperationResult::Extension { result, .. } => Ok(result),
        other => Err(anyhow!("unexpected response to {}: {:?}", method, other)),
    }
}

/// Follow `nextCursor` across pages of an extension list method, returning
/// every item under `key`.
async fn list_all(
    context: &AppContext,
    method: &str,
    key: &str,
    base: Value,
) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut params = base.clone();
        if let (Some(cursor), Some(obj)) = (&cursor, params.as_object_mut()) {
            obj.insert("cursor".to_owned(), json!(cursor));
        }
        let result = extension_request(context, method, params, None).await?;
        if let Some(page) = result.get(key).and_then(Value::as_array) {
            items.extend(page.iter().cloned());
        }
        match result.get("nextCursor").and_then(Value::as_str) {
            Some(next) if Some(next) != cursor.as_deref() => cursor = Some(next.to_owned()),
            _ => return Ok(items),
        }
    }
    context.services.event_broker.emit(RuntimeEvent::Info {
        app_id: context.config_name.clone(),
        message: format!(
            "stopped {} after {} pages; the list may be incomplete",
            method, MAX_PAGES
        ),
    });
    Ok(items)
}

fn print_ndjson(value: &Value) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{}", value);
    let _ = stdout.flush();
}

// ---------------------------------------------------------------------------
// Skills
// ---------------------------------------------------------------------------

/// A parsed skill entry (`Skill` in the extension schema).
#[derive(Debug, Clone)]
struct SkillEntry {
    uri: String,
    name: String,
    description: String,
    frontmatter: Value,
    /// `None` when the skill is `"dynamic"`.
    files: Option<Vec<SkillFile>>,
    raw: Value,
}

#[derive(Debug, Clone, PartialEq)]
struct SkillFile {
    uri: String,
    digest: String,
    size: u64,
}

impl SkillEntry {
    fn parse(raw: &Value) -> Result<Self> {
        let uri = raw
            .get("uri")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("skill entry without a uri"))?
            .to_owned();
        let frontmatter = raw
            .get("frontmatter")
            .filter(|value| value.is_object())
            .cloned()
            .ok_or_else(|| anyhow!("skill '{}' has no frontmatter object", uri))?;
        let field = |key: &str| {
            frontmatter
                .get(key)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .ok_or_else(|| anyhow!("skill '{}' frontmatter lacks '{}'", uri, key))
        };
        let name = field("name")?;
        let description = field("description")?;
        let files = match raw.get("resources") {
            Some(Value::String(kind)) if kind == "dynamic" => None,
            Some(Value::Array(list)) => Some(
                list.iter()
                    .map(|file| {
                        let uri = file.get("uri").and_then(Value::as_str);
                        let digest = file.get("digest").and_then(Value::as_str);
                        let size = file.get("size").and_then(Value::as_u64);
                        match (uri, digest, size) {
                            (Some(uri), Some(digest), Some(size)) => Ok(SkillFile {
                                uri: uri.to_owned(),
                                digest: digest.to_owned(),
                                size,
                            }),
                            _ => Err(anyhow!("skill file entry needs uri, digest and size")),
                        }
                    })
                    .collect::<Result<Vec<_>>>()?,
            ),
            // MUST NOT load an entry with no or malformed `resources`.
            _ => {
                return Err(anyhow!(
                    "skill '{}' has an invalid resources manifest (expected an array or \"dynamic\")",
                    uri
                ));
            }
        };
        Ok(Self {
            uri,
            name,
            description,
            frontmatter,
            files,
            raw: raw.clone(),
        })
    }

    /// Directory containing SKILL.md — relative references resolve here.
    fn root(&self) -> &str {
        self.uri
            .rsplit_once('/')
            .map(|(root, _)| root)
            .unwrap_or("")
    }

    fn total_size(&self) -> Option<u64> {
        self.files
            .as_ref()
            .map(|files| files.iter().map(|file| file.size).sum())
    }

    fn check_limits(&self) -> Result<()> {
        if let Some(files) = &self.files {
            if files.len() > SKILL_MAX_RESOURCES {
                return Err(anyhow!(
                    "skill '{}' lists {} files, above the {} the Skills extension guarantees; not loading it",
                    self.name,
                    files.len(),
                    SKILL_MAX_RESOURCES
                ));
            }
            let total = self.total_size().unwrap_or(0);
            if total > SKILL_MAX_TOTAL_BYTES {
                return Err(anyhow!(
                    "skill '{}' totals {} bytes, above the 16 MiB the Skills extension guarantees; not loading it",
                    self.name,
                    total
                ));
            }
            if !files.iter().any(|file| file.uri == self.uri) {
                return Err(anyhow!(
                    "skill '{}' manifest does not include its own SKILL.md",
                    self.name
                ));
            }
        }
        Ok(())
    }
}

async fn list_skills(context: &AppContext) -> Result<Vec<SkillEntry>> {
    let raw = list_all(context, "skills/list", "skills", json!({})).await?;
    let mut skills = Vec::new();
    for entry in &raw {
        match SkillEntry::parse(entry) {
            Ok(skill) => skills.push(skill),
            Err(error) => context.services.event_broker.emit(RuntimeEvent::Info {
                app_id: context.config_name.clone(),
                message: format!("skipping invalid skill entry: {:#}", error),
            }),
        }
    }
    Ok(skills)
}

async fn get_skill(context: &AppContext, uri: &str) -> Result<SkillEntry> {
    let result = extension_request(context, "skills/get", json!({ "uri": uri }), None).await?;
    let skill = result
        .get("skill")
        .ok_or_else(|| anyhow!("skills/get result has no skill"))?;
    SkillEntry::parse(skill)
}

/// A fresh entry for `uri` from `skills/get`, falling back to `listed` (or
/// to the listing) when the server answers `skills/get` without a usable
/// entry — not implemented, or an empty result. Either entry is
/// authoritative for verification. An explicit "no such skill" (`-32602`)
/// is final: the server has said the skill is not served.
async fn fresh_skill(
    context: &AppContext,
    uri: &str,
    listed: Option<SkillEntry>,
) -> Result<SkillEntry> {
    let error = match get_skill(context, uri).await {
        Ok(entry) => return Ok(entry),
        Err(error) if rpc_error_code(&error) == Some(ERROR_INVALID_PARAMS) => return Err(error),
        Err(error) => error,
    };
    let listed = match listed {
        Some(entry) => Some(entry),
        None => list_skills(context)
            .await?
            .into_iter()
            .find(|entry| entry.uri == uri),
    };
    let Some(entry) = listed else {
        return Err(error);
    };
    context.services.event_broker.emit(RuntimeEvent::Info {
        app_id: context.config_name.clone(),
        message: format!(
            "skills/get gave no entry for {} ({:#}); verifying against the skills/list entry",
            uri, error
        ),
    });
    Ok(entry)
}

/// Resolve a user-supplied name or URI to a fresh entry. Names are matched
/// within this server's listing; duplicates are reported rather than
/// silently resolved (hosts MUST NOT assume name uniqueness).
async fn resolve_skill(context: &AppContext, skill: &str) -> Result<SkillEntry> {
    if skill.contains("://") {
        return fresh_skill(context, skill, None).await;
    }
    let matches: Vec<SkillEntry> = list_skills(context)
        .await?
        .into_iter()
        .filter(|entry| entry.name == skill)
        .collect();
    match matches.as_slice() {
        [] => Err(anyhow!(
            "no skill named '{}' in the server's listing; pass the URI of its SKILL.md instead",
            skill
        )),
        [only] => fresh_skill(context, &only.uri, Some(only.clone())).await,
        many => Err(anyhow!(
            "skill name '{}' is ambiguous on this server; use one of: {}",
            skill,
            many.iter()
                .map(|entry| entry.uri.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Raw bytes of a resource read (text as UTF-8, blobs base64-decoded).
async fn read_resource_bytes(context: &AppContext, uri: &str) -> Result<Vec<u8>> {
    match context
        .perform(McpOperation::ReadResource {
            uri: uri.to_owned(),
        })
        .await?
    {
        McpOperationResult::Resource { text, data, .. } => {
            if let Some(text) = text {
                return Ok(text.into_bytes());
            }
            let blob = data
                .get("blob")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("resource '{}' returned neither text nor blob", uri))?;
            base64::engine::general_purpose::STANDARD
                .decode(blob.trim())
                .map_err(|error| anyhow!("resource '{}' blob is not base64: {}", uri, error))
        }
        other => Err(anyhow!(
            "unexpected response reading '{}': {:?}",
            uri,
            other
        )),
    }
}

fn sha256_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// Verify fetched bytes against the manifest entry (size, then digest).
fn verify_file(file: &SkillFile, bytes: &[u8]) -> Result<()> {
    if bytes.len() as u64 != file.size {
        return Err(anyhow!(
            "'{}' is {} bytes but the skill manifest says {}; refusing unverified content",
            file.uri,
            bytes.len(),
            file.size
        ));
    }
    let actual = sha256_digest(bytes);
    if !actual.eq_ignore_ascii_case(&file.digest) {
        return Err(anyhow!(
            "'{}' does not match its manifest digest (expected {}, got {}); refusing unverified content",
            file.uri,
            file.digest,
            actual
        ));
    }
    Ok(())
}

/// YAML frontmatter of a SKILL.md, as JSON.
fn parse_frontmatter(markdown: &str) -> Result<Value> {
    let body = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let rest = body
        .strip_prefix("---\n")
        .or_else(|| body.strip_prefix("---\r\n"))
        .ok_or_else(|| anyhow!("SKILL.md does not begin with YAML frontmatter"))?;
    let end = rest
        .find("\n---")
        .ok_or_else(|| anyhow!("SKILL.md frontmatter is not terminated"))?;
    let yaml = &rest[..end];
    serde_saphyr::from_str::<Value>(yaml)
        .map_err(|error| anyhow!("SKILL.md frontmatter is not valid YAML: {}", error))
}

/// Fetch one of a skill's files, verified. Only files listed in the held
/// manifest may be read; for dynamic skills there is nothing to verify
/// against.
async fn fetch_skill_file(context: &AppContext, skill: &SkillEntry, uri: &str) -> Result<Vec<u8>> {
    let listed = match &skill.files {
        Some(files) => Some(
            files
                .iter()
                .find(|file| file.uri == uri)
                .ok_or_else(|| {
                    anyhow!(
                        "'{}' is not listed in skill '{}' — the skill may have changed; run `skills show` to refresh it",
                        uri,
                        skill.name
                    )
                })?
                .clone(),
        ),
        None => None,
    };
    let bytes = read_resource_bytes(context, uri).await?;
    if let Some(file) = &listed {
        verify_file(file, &bytes)?;
    }
    if uri == skill.uri {
        let markdown = String::from_utf8(bytes.clone())
            .map_err(|_| anyhow!("SKILL.md of '{}' is not UTF-8", skill.name))?;
        let frontmatter = parse_frontmatter(&markdown)?;
        if frontmatter != skill.frontmatter {
            return Err(anyhow!(
                "SKILL.md frontmatter of '{}' differs from the server's skill entry; refusing to load it",
                skill.name
            ));
        }
    }
    Ok(bytes)
}

/// Resolve `references/GUIDE.md` against the skill root.
fn resolve_relative(skill: &SkillEntry, path: &str) -> Result<String> {
    let mut segments: Vec<&str> = skill.root().split('/').collect();
    let prefix_len = segments.len();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if segments.len() <= prefix_len {
                    return Err(anyhow!("'{}' escapes the skill directory", path));
                }
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    Ok(segments.join("/"))
}

/// Local path for a skill file: `<out>/<config>/<authority+path>` so
/// same-URI skills from different servers land at distinct paths.
fn materialize_path(out: &str, origin: &str, uri: &str) -> Result<std::path::PathBuf> {
    let (scheme, rest) = uri
        .split_once("://")
        .ok_or_else(|| anyhow!("'{}' is not an absolute URI", uri))?;
    let mut path = std::path::PathBuf::from(out);
    path.push(sanitize_segment(origin));
    path.push(sanitize_segment(scheme));
    for segment in rest.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(anyhow!("'{}' contains a parent-directory segment", uri));
        }
        path.push(sanitize_segment(segment));
    }
    Ok(path)
}

fn sanitize_segment(segment: &str) -> String {
    segment
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '\0' => '_',
            c => c,
        })
        .collect()
}

fn describe_skill(skill: &SkillEntry) -> String {
    let files = match (&skill.files, skill.total_size()) {
        (Some(files), Some(total)) => format!("{} files, {} bytes", files.len(), total),
        _ => "dynamic (unverifiable)".to_owned(),
    };
    format!(
        "{}  {}  [{}]  {}",
        skill.name, skill.description, files, skill.uri
    )
}

pub async fn execute_skills(command: SkillsCommand, context: &AppContext) -> Result<CommandOutput> {
    let settings = require_extension(context, SKILLS_EXTENSION_ID).await?;
    let app = &context.config_name;
    match command {
        SkillsCommand::List => {
            let skills = list_skills(context).await?;
            let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
            for skill in &skills {
                *counts.entry(skill.name.as_str()).or_default() += 1;
            }
            let lines = skills
                .iter()
                .map(|skill| {
                    let mut line = describe_skill(skill);
                    if counts.get(skill.name.as_str()).copied().unwrap_or(0) > 1 {
                        line.push_str("  (name shared with another skill — address it by URI)");
                    }
                    line
                })
                .collect();
            Ok(CommandOutput::new(
                app,
                "skills list",
                format!("{} skill(s)", skills.len()),
                lines,
                json!({ "skills": skills.iter().map(|s| s.raw.clone()).collect::<Vec<_>>() }),
            ))
        }
        SkillsCommand::Show { skill } => {
            let entry = resolve_skill(context, &skill).await?;
            let mut lines = vec![describe_skill(&entry)];
            if let Some(files) = &entry.files {
                lines.extend(
                    files.iter().map(|file| {
                        format!("  {}  {} bytes  {}", file.uri, file.size, file.digest)
                    }),
                );
            }
            Ok(CommandOutput::new(
                app,
                "skills show",
                format!("skill {}", entry.name),
                lines,
                entry.raw.clone(),
            ))
        }
        SkillsCommand::Read { skill, file } => {
            let entry = resolve_skill(context, &skill).await?;
            entry.check_limits()?;
            let uri = match &file {
                Some(path) => resolve_relative(&entry, path)?,
                None => entry.uri.clone(),
            };
            let bytes = fetch_skill_file(context, &entry, &uri).await?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let verified = entry.files.is_some();
            Ok(CommandOutput::new(
                app,
                "skills read",
                format!(
                    "{} ({})",
                    uri,
                    if verified {
                        "digest verified"
                    } else {
                        "dynamic skill — not verifiable"
                    }
                ),
                text.lines().map(ToOwned::to_owned).collect(),
                json!({ "uri": uri, "verified": verified, "text": text }),
            ))
        }
        SkillsCommand::Pull {
            skill,
            out,
            allow_dynamic,
        } => {
            let entry = resolve_skill(context, &skill).await?;
            entry.check_limits()?;
            let uris: Vec<String> = match &entry.files {
                Some(files) => files.iter().map(|file| file.uri.clone()).collect(),
                None if allow_dynamic => vec![entry.uri.clone()],
                None => {
                    return Err(anyhow!(
                        "skill '{}' is dynamic: its files carry no digests and cannot be verified; pass --allow-dynamic to fetch its SKILL.md anyway",
                        entry.name
                    ));
                }
            };
            let mut written = Vec::new();
            let mut total = 0u64;
            for uri in &uris {
                let bytes = fetch_skill_file(context, &entry, uri).await?;
                total += bytes.len() as u64;
                if entry.files.is_none() && total > SKILL_MAX_TOTAL_BYTES {
                    return Err(anyhow!("dynamic skill '{}' exceeded 16 MiB", entry.name));
                }
                let path = materialize_path(&out, &context.config_name, uri)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, &bytes)?;
                written.push(path.display().to_string());
            }
            Ok(CommandOutput::new(
                app,
                "skills pull",
                format!(
                    "pulled {} file(s) of '{}' ({} bytes{})",
                    written.len(),
                    entry.name,
                    total,
                    if entry.files.is_some() {
                        ", all digests verified"
                    } else {
                        ", unverified"
                    }
                ),
                written.clone(),
                json!({ "skill": entry.raw, "files": written }),
            ))
        }
        SkillsCommand::ListDirectory { uri } => {
            if settings.get("directoryRead").and_then(Value::as_bool) != Some(true) {
                return Err(anyhow!(
                    "the server does not declare directoryRead; resources/directory/read is unavailable"
                ));
            }
            let children = list_all(
                context,
                "resources/directory/read",
                "resources",
                json!({ "uri": uri }),
            )
            .await?;
            let lines = children
                .iter()
                .map(|child| {
                    let uri = child.get("uri").and_then(Value::as_str).unwrap_or("?");
                    let dir =
                        child.get("mimeType").and_then(Value::as_str) == Some("inode/directory");
                    format!("{}{}", uri, if dir { "/" } else { "" })
                })
                .collect();
            Ok(CommandOutput::new(
                app,
                "skills ls-dir",
                format!("{} entr(ies) in {}", children.len(), uri),
                lines,
                json!({ "uri": uri, "resources": children }),
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// Event types from `events/list`, minus those with invalid `x-mcp-header`
/// annotations (which clients MUST exclude).
async fn list_event_types(context: &AppContext) -> Result<Vec<Value>> {
    let mut types = list_all(context, "events/list", "events", json!({})).await?;
    types.retain(|event| {
        let Some(schema) = event.get("inputSchema") else {
            return true;
        };
        match validate_header_annotations(schema) {
            Ok(()) => true,
            Err(error) => {
                let name = event.get("name").and_then(Value::as_str).unwrap_or("?");
                context.services.event_broker.emit(RuntimeEvent::Info {
                    app_id: context.config_name.clone(),
                    message: format!(
                        "excluding event type '{}': invalid x-mcp-header annotation: {:#}",
                        name, error
                    ),
                });
                false
            }
        }
    });
    Ok(types)
}

/// Look up an event type and make sure it supports `mode`.
async fn event_type(context: &AppContext, name: &str, mode: &str) -> Result<Value> {
    let event = list_event_types(context)
        .await?
        .into_iter()
        .find(|event| event.get("name").and_then(Value::as_str) == Some(name))
        .ok_or_else(|| anyhow!("the server offers no event type named '{}'", name))?;
    let modes: Vec<&str> = event
        .get("delivery")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !modes.contains(&mode) {
        return Err(anyhow!(
            "event type '{}' does not support {} delivery (supported: {})",
            name,
            mode,
            modes.join(", ")
        ));
    }
    Ok(event)
}

/// A fresh Standard Webhooks secret: `whsec_` + base64 of 32 random bytes.
fn generate_webhook_secret() -> String {
    let mut seed = Vec::with_capacity(48);
    for _ in 0..3 {
        seed.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    let bytes = Sha256::digest(&seed);
    format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

fn valid_webhook_secret(secret: &str) -> bool {
    secret
        .strip_prefix("whsec_")
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
        .is_some_and(|bytes| (24..=64).contains(&bytes.len()))
}

fn insert_opt(params: &mut Value, key: &str, value: Option<Value>) {
    if let (Some(value), Some(obj)) = (value, params.as_object_mut()) {
        obj.insert(key.to_owned(), value);
    }
}

pub async fn execute_events(command: EventsCommand, context: &AppContext) -> Result<CommandOutput> {
    require_extension(context, EVENTS_EXTENSION_ID).await?;
    let app = &context.config_name;
    match command {
        EventsCommand::List => {
            let types = list_event_types(context).await?;
            let lines = types
                .iter()
                .map(|event| {
                    let name = event.get("name").and_then(Value::as_str).unwrap_or("?");
                    let description = event
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let modes = event
                        .get("delivery")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .unwrap_or_default();
                    format!("{}  [{}]  {}", name, modes, description)
                })
                .collect();
            Ok(CommandOutput::new(
                app,
                "events list",
                format!("{} event type(s)", types.len()),
                lines,
                json!({ "events": types }),
            ))
        }
        EventsCommand::Poll {
            name,
            arguments,
            mut cursor,
            max_events,
            max_age_ms,
            watch,
            min_interval_ms,
        } => {
            let event = event_type(context, &name, "poll").await?;
            let schema = event.get("inputSchema").cloned();
            let mut delivered = Vec::new();
            loop {
                let mut params = json!({
                    "name": name,
                    "arguments": arguments,
                    "cursor": cursor,
                });
                insert_opt(&mut params, "maxEvents", max_events.map(Value::from));
                insert_opt(&mut params, "maxAgeMs", max_age_ms.map(Value::from));
                let result =
                    extension_request(context, "events/poll", params, schema.clone()).await?;
                let batch = result
                    .get("events")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                // Absent cursor means null: nothing to persist or replay.
                cursor = result
                    .get("cursor")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                if result.get("truncated").and_then(Value::as_bool) == Some(true) {
                    context.services.event_broker.emit(RuntimeEvent::Info {
                        app_id: app.clone(),
                        message: format!(
                            "events for '{}' were truncated: the cursor fell outside the server's retention window",
                            name
                        ),
                    });
                }
                if !watch {
                    let lines = batch.iter().map(|event| event.to_string()).collect();
                    return Ok(CommandOutput::new(
                        app,
                        "events poll",
                        format!(
                            "{} event(s); next cursor {}",
                            batch.len(),
                            cursor.as_deref().unwrap_or("null")
                        ),
                        lines,
                        result,
                    ));
                }
                for event in &batch {
                    print_ndjson(event);
                }
                delivered.extend(batch);
                if result.get("hasMore").and_then(Value::as_bool) == Some(true) {
                    continue; // drain the backlog immediately
                }
                let next = result
                    .get("nextPollMs")
                    .and_then(Value::as_u64)
                    .unwrap_or(min_interval_ms)
                    .max(min_interval_ms);
                tokio::time::sleep(Duration::from_millis(next)).await;
            }
        }
        EventsCommand::Stream {
            name,
            arguments,
            cursor,
            max_age_ms,
            heartbeat_ms,
            limit,
        } => {
            let event = event_type(context, &name, "push").await?;
            let mut params = json!({ "name": name, "arguments": arguments, "cursor": cursor });
            insert_opt(&mut params, "maxAgeMs", max_age_ms.map(Value::from));
            insert_opt(&mut params, "heartbeatMs", heartbeat_ms.map(Value::from));
            let mut count = 0u64;
            let mut last_cursor: Option<String> = None;
            let broker = context.services.event_broker.clone();
            let app_id = app.clone();
            let mut sink = |method: &str, params: &Value| -> bool {
                if let Some(next) = params.get("cursor") {
                    last_cursor = next.as_str().map(ToOwned::to_owned);
                }
                match method {
                    "notifications/events/event" => {
                        let mut event = params.clone();
                        if let Some(obj) = event.as_object_mut() {
                            obj.remove("_meta");
                        }
                        print_ndjson(&event);
                        count += 1;
                        limit.is_none_or(|limit| count < limit)
                    }
                    "notifications/events/terminated" => {
                        broker.emit(RuntimeEvent::Info {
                            app_id: app_id.clone(),
                            message: format!("server terminated the event stream: {}", params),
                        });
                        false
                    }
                    "notifications/events/error" | "notifications/events/active" => {
                        broker.emit(RuntimeEvent::Info {
                            app_id: app_id.clone(),
                            message: format!("{}: {}", method, params),
                        });
                        true
                    }
                    _ => true,
                }
            };
            context
                .services
                .mcp_client
                .stream_request(
                    app,
                    StreamRequest {
                        method: "events/stream".to_owned(),
                        params,
                        header_schema: event.get("inputSchema").cloned(),
                    },
                    &context.services.event_broker,
                    &mut sink,
                )
                .await?;
            Ok(CommandOutput::new(
                app,
                "events stream",
                format!(
                    "stream closed after {} event(s); resume with --cursor {}",
                    count,
                    last_cursor.as_deref().unwrap_or("null")
                ),
                Vec::new(),
                json!({ "events": count, "cursor": last_cursor }),
            ))
        }
        EventsCommand::Subscribe {
            name,
            arguments,
            url,
            secret,
            cursor,
            ttl_ms,
            no_expiry,
        } => {
            if !url.starts_with("https://") {
                return Err(anyhow!("webhook callback URLs must use https://"));
            }
            let event = event_type(context, &name, "webhook").await?;
            let generated = secret.is_none();
            let secret = secret.unwrap_or_else(generate_webhook_secret);
            if !valid_webhook_secret(&secret) {
                return Err(anyhow!(
                    "--secret must be whsec_ followed by base64 of 24-64 random bytes"
                ));
            }
            let mut params = json!({
                "name": name,
                "arguments": arguments,
                "delivery": { "mode": "webhook", "url": url, "secret": secret },
                "cursor": cursor,
            });
            if no_expiry {
                insert_opt(&mut params, "ttlMs", Some(Value::Null));
            } else {
                insert_opt(&mut params, "ttlMs", ttl_ms.map(Value::from));
            }
            let result = extension_request(
                context,
                "events/subscribe",
                params,
                event.get("inputSchema").cloned(),
            )
            .await?;
            let refresh = result
                .get("refreshBefore")
                .and_then(Value::as_str)
                .map(|at| format!("refresh before {at}"))
                .unwrap_or_else(|| "no expiry".to_owned());
            let mut lines = vec![
                format!(
                    "subscription id: {}",
                    result.get("id").and_then(Value::as_str).unwrap_or("?")
                ),
                refresh,
                format!(
                    "cursor: {}",
                    result
                        .get("cursor")
                        .and_then(Value::as_str)
                        .unwrap_or("null")
                ),
            ];
            if generated {
                lines.push(format!(
                    "secret: {} (configure your receiver with it; pass it again via --secret when refreshing)",
                    secret
                ));
            }
            let mut data = result.clone();
            if generated && let Some(obj) = data.as_object_mut() {
                obj.insert("secret".to_owned(), json!(secret));
            }
            Ok(CommandOutput::new(
                app,
                "events subscribe",
                format!("webhook subscription for '{}' registered", name),
                lines,
                data,
            ))
        }
        EventsCommand::Unsubscribe {
            name,
            arguments,
            url,
        } => {
            let event = event_type(context, &name, "webhook").await?;
            let result = extension_request(
                context,
                "events/unsubscribe",
                json!({ "name": name, "arguments": arguments, "delivery": { "url": url } }),
                event.get("inputSchema").cloned(),
            )
            .await?;
            Ok(CommandOutput::new(
                app,
                "events unsubscribe",
                format!("webhook subscription for '{}' removed", name),
                Vec::new(),
                result,
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// watch — long-lived subscriptions/listen
// ---------------------------------------------------------------------------

pub async fn execute_watch(command: WatchCommand, context: &AppContext) -> Result<CommandOutput> {
    let app = &context.config_name;
    let mut filter = Map::new();
    if command.tools {
        filter.insert("toolsListChanged".to_owned(), json!(true));
    }
    if command.prompts {
        filter.insert("promptsListChanged".to_owned(), json!(true));
    }
    if command.resources {
        filter.insert("resourcesListChanged".to_owned(), json!(true));
    }
    if !command.resource_uris.is_empty() {
        filter.insert(
            "resourceSubscriptions".to_owned(),
            json!(command.resource_uris),
        );
    }
    if command.events {
        require_extension(context, EVENTS_EXTENSION_ID).await?;
        filter.insert("eventsListChanged".to_owned(), json!(true));
    }
    if !command.task_ids.is_empty() {
        filter.insert("taskIds".to_owned(), json!(command.task_ids));
    }
    let mut count = 0u64;
    let limit = command.limit;
    let mut sink = |method: &str, params: &Value| -> bool {
        let mut params = params.clone();
        if let Some(obj) = params.as_object_mut() {
            obj.remove("_meta");
        }
        print_ndjson(&json!({ "method": method, "params": params }));
        if method == "notifications/subscriptions/acknowledged" {
            return true;
        }
        count += 1;
        limit.is_none_or(|limit| count < limit)
    };
    context
        .services
        .mcp_client
        .stream_request(
            app,
            StreamRequest {
                method: "subscriptions/listen".to_owned(),
                params: json!({ "notifications": Value::Object(filter) }),
                header_schema: None,
            },
            &context.services.event_broker,
            &mut sink,
        )
        .await?;
    Ok(CommandOutput::new(
        app,
        "watch",
        format!("listen stream closed after {} notification(s)", count),
        Vec::new(),
        json!({ "notifications": count }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(files: Value) -> SkillEntry {
        SkillEntry::parse(&json!({
            "uri": "skill://acme/billing/refunds/SKILL.md",
            "frontmatter": { "name": "refunds", "description": "Process refunds" },
            "resources": files,
        }))
        .expect("entry parses")
    }

    #[test]
    fn skill_entries_require_a_manifest_or_dynamic() {
        assert!(
            SkillEntry::parse(&json!({
                "uri": "skill://a/x/SKILL.md",
                "frontmatter": { "name": "x", "description": "d" }
            }))
            .is_err()
        );
        assert!(entry(json!("dynamic")).files.is_none());
        assert!(
            SkillEntry::parse(&json!({
                "uri": "skill://a/x/SKILL.md",
                "frontmatter": { "name": "x", "description": "d" },
                "resources": "something-else"
            }))
            .is_err()
        );
    }

    #[test]
    fn digest_and_size_are_both_verified() {
        let bytes = b"hello";
        let good = SkillFile {
            uri: "skill://a/x/SKILL.md".to_owned(),
            digest: sha256_digest(bytes),
            size: 5,
        };
        assert!(verify_file(&good, bytes).is_ok());
        let wrong_size = SkillFile {
            size: 4,
            ..good.clone()
        };
        assert!(verify_file(&wrong_size, bytes).is_err());
        let wrong_digest = SkillFile {
            digest: sha256_digest(b"world"),
            ..good
        };
        assert!(verify_file(&wrong_digest, bytes).is_err());
    }

    #[test]
    fn relative_references_resolve_against_the_skill_root() {
        let skill = entry(json!([]));
        assert_eq!(
            resolve_relative(&skill, "references/GUIDE.md").unwrap(),
            "skill://acme/billing/refunds/references/GUIDE.md"
        );
        assert!(resolve_relative(&skill, "../../escape.md").is_err());
    }

    #[test]
    fn frontmatter_is_parsed_from_skill_md() {
        let md = "---\nname: refunds\ndescription: Process refunds\n---\n# Refunds\n";
        assert_eq!(
            parse_frontmatter(md).unwrap(),
            json!({ "name": "refunds", "description": "Process refunds" })
        );
        assert!(parse_frontmatter("# no frontmatter").is_err());
    }

    #[test]
    fn materialized_paths_encode_the_server_identity() {
        let path = materialize_path("out", "docs", "skill://acme/refunds/SKILL.md").unwrap();
        assert_eq!(
            path,
            std::path::PathBuf::from("out/docs/skill/acme/refunds/SKILL.md")
        );
        assert!(materialize_path("out", "docs", "skill://acme/../etc/passwd").is_err());
    }

    #[test]
    fn limits_are_enforced_from_the_manifest() {
        let skill = entry(json!([
            { "uri": "skill://acme/billing/refunds/SKILL.md", "digest": "sha256:00", "size": 17_000_000 }
        ]));
        assert!(skill.check_limits().is_err());
        let missing_self = entry(json!([
            { "uri": "skill://acme/billing/refunds/other.md", "digest": "sha256:00", "size": 1 }
        ]));
        assert!(missing_self.check_limits().is_err());
    }

    #[test]
    fn generated_webhook_secrets_are_valid_standard_webhooks_secrets() {
        let secret = generate_webhook_secret();
        assert!(valid_webhook_secret(&secret), "{secret}");
        assert!(!valid_webhook_secret("whsec_short"));
        assert!(!valid_webhook_secret("not-a-secret"));
    }
}
