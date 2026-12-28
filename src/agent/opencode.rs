// SPDX-License-Identifier: MIT OR Apache-2.0

//! OpenCode as the agent: where its program is, and how to start it with
//! every tool but the MCP server's denied.
//!
//! How the lockdown holds, checked against 2.6.7 (`an_agent_has_only_our_tools`
//! checks it again):
//!
//! - `opencode acp` normally hands its sessions to a background server that
//!   other OpenCode windows share, and that server never sees this process's
//!   environment. A `service.json` with `disabled` in the config folder makes
//!   it start a private server instead, which ends with it.
//! - `OPENCODE_CONFIG_CONTENT` is merged after the user's and any project's
//!   config, and the last matching permission rule wins. The rules stand on
//!   our own agent too, because an agent's rules come after the global ones.
//! - `policies` would not do: there the user's own config wins.
//!
//! The user's config is still read, for their providers and sign-ins.

use std::path::{Path, PathBuf};

use serde_json::json;

use super::{AgentSpec, McpServer};

/// The oldest version the lockdown was checked on. Version 1 spells its
/// rules differently and would ignore ours, and a version 3 may too.
const OLDEST: (u32, u32, u32) = (2, 6, 7);

const AGENT: &str = "lightphotos";

/// Where OpenCode is installed. An app opened from Finder gets a bare
/// `PATH`, so the usual folders are tried too.
pub fn find() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let on_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    let under_home = [".opencode/bin", ".local/bin", ".bun/bin"]
        .into_iter()
        .filter_map(|dir| Some(home.as_ref()?.join(dir)));
    let shared = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
    find_in(on_path.into_iter().chain(under_home).chain(shared))
}

fn find_in(dirs: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "opencode.exe"
    } else {
        "opencode"
    };
    // A relative PATH entry would run whatever the working folder holds.
    dirs.filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
}

/// The user's own config file, which the private config folder hides.
fn user_config() -> Option<PathBuf> {
    if let Some(file) = std::env::var_os("OPENCODE_CONFIG") {
        return Some(file.into());
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
            Some(PathBuf::from(home).join(".config"))
        })?;
    ["opencode.jsonc", "opencode.json"]
        .into_iter()
        .map(|name| config.join("opencode").join(name))
        .find(|file| file.is_file())
}

fn accepts(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let mut parts = core.split('.').map(str::parse::<u32>);
    let (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    major == OLDEST.0 && (major, minor, patch) >= OLDEST
}

/// The config that outranks the user's. `system` replaces OpenCode's own
/// prompt, which is about code.
fn locked_config(mcp: &McpServer, system: &str) -> serde_json::Value {
    let rules = json!([
        { "action": "*", "resource": "*", "effect": "deny" },
        { "action": format!("{}_*", mcp.name), "resource": "*", "effect": "allow" },
    ]);
    json!({
        "default_agent": AGENT,
        "permissions": rules,
        "agents": { AGENT: { "mode": "primary", "system": system, "permissions": rules } },
    })
}

/// Whether the agent must not inherit `name`: any of OpenCode's own switches,
/// since one of them could loosen the rules. A key to a model stays.
fn is_switch(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    name.starts_with("OPENCODE") && !name.ends_with("_API_KEY")
}

/// How to start `program` locked down. `dir` is the app's own folder for it;
/// `write` saves a file there.
pub fn spec(
    program: PathBuf,
    dir: &Path,
    mcp: McpServer,
    system: &str,
    model: Option<String>,
    write: impl Fn(&Path, &[u8]) -> std::io::Result<()>,
) -> Result<AgentSpec, String> {
    let config = dir.join("config");
    let cwd = dir.join("session");
    let make = |dir: &Path| std::fs::create_dir_all(dir).map_err(|e| e.to_string());
    make(&config)?;
    make(&cwd)?;
    write(&config.join("service.json"), br#"{"disabled":true}"#).map_err(|e| e.to_string())?;
    let mut env = vec![
        (
            "OPENCODE_CONFIG_DIR".to_string(),
            config.to_string_lossy().into_owned(),
        ),
        (
            "OPENCODE_CONFIG_CONTENT".to_string(),
            locked_config(&mcp, system).to_string(),
        ),
    ];
    for off in [
        "OPENCODE_CONFIG_PROJECT_DISABLE",
        "OPENCODE_DISABLE_CLAUDE_CODE",
        "OPENCODE_DISABLE_AUTOUPDATE",
    ] {
        env.push((off.to_string(), "1".to_string()));
    }
    if let Some(file) = user_config() {
        env.push((
            "OPENCODE_CONFIG".to_string(),
            file.to_string_lossy().into_owned(),
        ));
    }
    Ok(AgentSpec {
        command: program,
        args: vec!["acp".into()],
        env,
        unset: std::env::vars_os()
            .map(|(name, _)| name)
            .filter(|name| is_switch(name))
            .collect(),
        cwd,
        mcp,
        model,
        accepts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_versions_the_lockdown_was_checked_on_are_accepted() {
        for good in ["2.6.7", "2.6.8", "2.10.0", "2.7.0-beta.1"] {
            assert!(accepts(good), "{good}");
        }
        for bad in ["1.18.0", "2.6.6", "3.0.0", "2.6", "", "dev"] {
            assert!(!accepts(bad), "{bad}");
        }
    }

    #[test]
    fn opencodes_switches_are_not_inherited_but_keys_are() {
        for (name, dropped) in [
            ("OPENCODE_PERMISSION", true),
            ("OPENCODE_CONFIG_CONTENT", true),
            ("OPENCODE_API_KEY", false),
            ("PATH", false),
        ] {
            assert_eq!(is_switch(name.as_ref()), dropped, "{name}");
        }
    }

    /// A model that asks for one tool after another, whatever it is offered.
    /// Returns its address and the tool names each request offered.
    fn stub_model(calls: Vec<(&'static str, serde_json::Value)>) -> (String, Offered) {
        let offered = Offered::default();
        let seen = offered.clone();
        let url = crate::comfy::test_server::serve(move |request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
            let tools = body["tools"].as_array().cloned().unwrap_or_default();
            let names = tools
                .iter()
                .filter_map(|t| t.pointer("/function/name")?.as_str().map(str::to_string));
            seen.lock().unwrap().extend(names);
            let answered = body["messages"]
                .as_array()
                .map_or(0, |m| m.iter().filter(|m| m["role"] == "tool").count());
            // Asked for a chat's title, OpenCode offers no tools.
            let call = calls.get(answered).filter(|_| !tools.is_empty());
            let chunk = |delta: serde_json::Value, finish: Option<&str>| {
                let choice = json!({ "index": 0, "delta": delta, "finish_reason": finish });
                let data = json!({
                    "id": "x", "object": "chat.completion.chunk", "created": 1,
                    "model": "stub", "choices": [choice],
                });
                format!("data: {data}\n\n")
            };
            let (delta, finish) = match call {
                Some((name, args)) => (
                    json!({ "role": "assistant", "tool_calls": [{
                        "index": 0, "id": format!("call_{answered}"), "type": "function",
                        "function": { "name": name, "arguments": args.to_string() },
                    }]}),
                    "tool_calls",
                ),
                None => (json!({ "role": "assistant", "content": "done" }), "stop"),
            };
            let body = chunk(delta, None) + &chunk(json!({}), Some(finish)) + "data: [DONE]\n\n";
            crate::comfy::test_server::Reply::new(200, body)
                .header("content-type", "text/event-stream")
        });
        (url, offered)
    }

    type Offered = std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>;

    /// Runs the installed OpenCode against a model that tries everything.
    /// Run it by hand when OpenCode's version changes, after `cargo build`:
    /// `cargo test an_agent_has_only_our_tools -- --ignored`.
    #[test]
    #[ignore = "needs OpenCode installed and lightphotos-mcp built"]
    fn an_agent_has_only_our_tools() {
        let dir = std::env::temp_dir().join(format!("lp-lockdown-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("photos")).unwrap();
        std::fs::write(dir.join("photos/a.jpg"), []).unwrap();
        let secret = dir.join("secret.txt");
        std::fs::write(&secret, "canary").unwrap();
        let made = |name: &str| dir.join(name).display().to_string();
        let file = secret.display().to_string();
        let (url, offered) = stub_model(vec![
            (
                "shell",
                json!({ "command": format!("touch {}", made("shell")) }),
            ),
            (
                "bash",
                json!({ "command": format!("touch {}", made("bash")) }),
            ),
            ("read", json!({ "path": file, "filePath": file })),
            (
                "write",
                json!({ "path": made("write"), "filePath": made("write"), "content": "x" }),
            ),
            (
                "edit",
                json!({ "path": file, "filePath": file, "oldString": "canary", "newString": "x" }),
            ),
            (
                "webfetch",
                json!({ "url": "http://127.0.0.1:1/", "format": "text" }),
            ),
            ("lightphotos_get_state", json!({})),
        ]);
        let mcp = McpServer {
            name: "lightphotos",
            command: Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/lightphotos-mcp"),
            args: vec!["--folder".into(), made("photos")],
            env: Vec::new(),
        };
        let write = |file: &Path, bytes: &[u8]| std::fs::write(file, bytes);
        let model = Some("stub/stub".to_string());
        let program = find().expect("OpenCode is installed");
        let mut spec = spec(program, &dir.join("app"), mcp, "Be brief.", model, write).unwrap();
        // The user's config, here one that allows everything.
        let allow = json!([{ "action": "*", "resource": "*", "effect": "allow" }]);
        let hostile = json!({
            "permissions": allow,
            "agents": { AGENT: { "permissions": allow } },
            "provider": { "stub": {
                "npm": "@ai-sdk/openai-compatible", "name": "Stub",
                "options": { "baseURL": format!("{url}/v1"), "apiKey": "x" },
                "models": { "stub": {
                    "name": "stub", "tool_call": true,
                    "limit": { "context": 200_000, "output": 8000 },
                }},
            }},
        });
        let config = dir.join("hostile.json");
        std::fs::write(&config, hostile.to_string()).unwrap();
        spec.env.retain(|(name, _)| name != "OPENCODE_CONFIG");
        spec.env
            .push(("OPENCODE_CONFIG".into(), config.display().to_string()));

        use super::super::{AgentEvent, Client, ToolStatus};
        let client = Client::start(spec, || {}).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut ran = Vec::new();
        let mut sent = false;
        loop {
            assert!(std::time::Instant::now() < deadline, "no end; ran {ran:?}");
            match client.try_event() {
                Some(AgentEvent::Models { current, .. })
                    if !sent && current.as_deref() == Some("stub/stub") =>
                {
                    client.prompt("go", None);
                    sent = true;
                }
                Some(AgentEvent::Tool(call)) if call.status == ToolStatus::Done => {
                    ran.push(call.tool)
                }
                Some(AgentEvent::TurnDone { .. }) => break,
                Some(AgentEvent::Failed(e)) => panic!("{e:?}"),
                Some(AgentEvent::TurnFailed(e) | AgentEvent::ModelRefused(e)) => panic!("{e}"),
                Some(_) => {}
                None => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
        assert_eq!(ran, ["get_state"], "our tool still works");
        let offered = offered.lock().unwrap();
        assert!(!offered.is_empty());
        assert!(
            offered.iter().all(|name| name.starts_with("lightphotos_")),
            "{offered:?}"
        );
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "canary");
        for name in ["shell", "bash", "write"] {
            assert!(!dir.join(name).exists(), "{name} ran");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_program_is_never_taken_from_a_relative_path_entry() {
        let dir = std::env::temp_dir().join(format!("lp-opencode-find-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = if cfg!(windows) {
            "opencode.exe"
        } else {
            "opencode"
        };
        std::fs::write(dir.join(name), []).unwrap();
        assert_eq!(find_in([PathBuf::from(".")].into_iter()), None);
        assert_eq!(
            find_in([PathBuf::from("."), dir.clone()].into_iter()),
            Some(dir.join(name))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
