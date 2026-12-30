//! Runtime services and command execution.
//!
//! Everything in this module exists to turn a resolved
//! [`dispatch::DispatchTarget`](crate::dispatch::DispatchTarget) into
//! side effects:
//!
//! - [`host`] — the execution engine. Given a dispatch target and an
//!   [`AppContext`](crate::apps::AppContext), it picks between the
//!   dynamic and static CLI, drives the MCP operation, renders output,
//!   and handles host-level subcommands (`config`, `link`, `use`,
//!   `daemon`, `man`). Also owns the `mcp-<server>-<tool>` shim runtime.
//! - [`state`] — the on-disk state store. Discovery inventory cache,
//!   negotiated capability snapshots, auth session records, job records
//!   for background operations. Backed by JSON files under the project
//!   data dir.
//! - [`snapshot`] — portable inventory snapshots that a published CLI
//!   ships so its commands exist before any discovery has run.
//! - [`events`] — the in-process event bus. [`RuntimeEvent`] carries
//!   progress, logs, list-changes, resource-updated, info messages, and
//!   tool display for sampling. [`EventBroker`] fans out to one or more
//!   [`EventSink`]s (stderr, HTTP webhook, Unix socket, SSE server,
//!   command exec).
//! - [`sinks`] — concrete `EventSink` implementations.
//! - [`daemon`] — long-running IPC daemon that holds warm MCP
//!   connections so repeated invocations don't pay the init cost.
//! - [`token_store`] — owner-only (0600) store for bearer tokens, OAuth
//!   refresh material, and per-issuer client registrations.

#[cfg(unix)]
pub mod daemon;
mod events;
mod host;
mod sinks;
mod snapshot;
mod state;
mod token_store;

pub use events::{EventBroker, EventSink, MemoryEventSink, RuntimeEvent, StderrEventSink};
pub use host::{RuntimeHost, RuntimeServices};
#[cfg(unix)]
pub use sinks::UnixSocketSink;
#[cfg(windows)]
pub use sinks::windows_system_program;
pub use sinks::{CommandExecSink, HttpWebhookSink, SseServerSink, windows_event_command_problem};
pub use snapshot::{InventorySnapshot, SNAPSHOT_SCHEMA_VERSION};
pub use state::{
    AuthSessionRecord, AuthSessionState, CategoryFreshness, DiscoveryInventoryView, JobRecord,
    JobStatus, NegotiatedCapabilityView, StateStore,
};
pub use token_store::{StoredClientRegistration, StoredToken, TokenStore};
