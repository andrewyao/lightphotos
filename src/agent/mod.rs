// SPDX-License-Identifier: MIT OR Apache-2.0

//! A client for the Agent Client Protocol (ACP, version 1): it starts an
//! agent the user has installed, hands it one MCP server, and turns its
//! JSON-RPC lines into [`AgentEvent`]s. It knows nothing about photos or the
//! app, so another app can lift it as it is. Native only.
//!
//! The agent reads text that strangers can write, so it must hold no tool
//! but the MCP server's. Three things see to that:
//!
//! - `opencode` starts a private server whose policy denies every other tool.
//! - The client refuses every permission request. The allowed tools need none.
//! - A tool call from outside the MCP server that completes anyway ends the
//!   session ([`AgentError::ForeignTool`]).

mod client;
pub mod opencode;
mod rpc;

pub use client::Client;

use std::ffi::OsString;
use std::path::PathBuf;

/// The MCP server an agent gets, started by the agent over stdio.
#[derive(Clone, Debug)]
pub struct McpServer {
    pub name: &'static str,
    pub command: PathBuf,
    pub args: Vec<String>,
    /// Secrets go here, not in `args`, which `ps` shows to every user.
    pub env: Vec<(String, String)>,
}

impl McpServer {
    /// Whether `tool`, as the agent names it, is one of this server's.
    fn owns(&self, tool: &str) -> bool {
        tool.strip_prefix(self.name)
            .is_some_and(|rest| rest.starts_with('_'))
    }
}

/// How to start an agent.
#[derive(Clone, Debug)]
pub struct AgentSpec {
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Variables the agent must not inherit from the app.
    pub unset: Vec<OsString>,
    /// The session's folder: empty, and the app's own.
    pub cwd: PathBuf,
    pub mcp: McpServer,
    /// The model to switch to, when the agent still offers it.
    pub model: Option<String>,
    /// Whether the agent's reported version is one whose lockdown is known
    /// to hold.
    pub accepts: fn(&str) -> bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    /// The tool's name without the MCP server's prefix.
    pub tool: String,
    pub status: ToolStatus,
    /// The call's arguments, once the agent has sent them.
    pub input: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    /// The session takes prompts.
    Ready,
    /// The models on offer and the one in use. Comes before `Ready`, and
    /// again whenever the list or the choice changes.
    Models {
        models: Vec<Model>,
        current: Option<String>,
    },
    /// More of the reply. `message` changes when a new message starts.
    Text {
        message: String,
        text: String,
    },
    Tool(ToolCall),
    /// The turn is over. `cancelled` when `Client::cancel` ended it.
    TurnDone {
        cancelled: bool,
    },
    /// The turn failed; the session goes on.
    TurnFailed(String),
    /// The model could not be switched; the session goes on.
    ModelRefused(String),
    /// The session is over.
    Failed(AgentError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentError {
    /// The program did not start.
    Start(String),
    /// Not a version whose lockdown is known to hold.
    Version(String),
    /// The program ended or closed its output.
    Stopped,
    /// It refused to open a session, or broke the protocol.
    Protocol(String),
    /// It ran a tool that is not the MCP server's.
    ForeignTool(String),
}
