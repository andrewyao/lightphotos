// SPDX-License-Identifier: MIT OR Apache-2.0

//! One session with one agent process. A reader thread turns the agent's
//! lines into events; a writer thread sends ours, so a stalled agent never
//! blocks the caller. Dropping the client ends both and the process.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::rpc::{self, Incoming};
use super::{AgentError, AgentEvent, AgentSpec, McpServer, Model, ToolCall, ToolStatus};

/// How long the agent has to end by itself once its input closes.
const EXIT_GRACE: Duration = Duration::from_secs(3);

/// What a request we sent asked for, to read its reply by.
#[derive(Clone, Copy)]
enum Call {
    Initialize,
    NewSession,
    Prompt,
    SetModel,
}

enum Out {
    Send(Value),
    /// Closes the agent's input, which ends it.
    Close,
}

#[derive(Default)]
struct State {
    session: Option<String>,
    next_id: u64,
    pending: HashMap<u64, Call>,
}

/// The sending half, shared by the caller and the reader thread.
#[derive(Clone)]
struct Link {
    out: Sender<Out>,
    state: Arc<Mutex<State>>,
}

impl Link {
    fn new(out: Sender<Out>) -> Link {
        Link {
            out,
            state: Arc::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A closed channel means the agent is gone, which the reader reports.
    fn send(&self, message: Value) {
        let _ = self.out.send(Out::Send(message));
    }

    fn call(&self, call: Call, method: &str, params: Value) {
        let id = {
            let mut state = self.state();
            state.next_id += 1;
            let id = state.next_id;
            state.pending.insert(id, call);
            id
        };
        self.send(rpc::request(id, method, params));
    }

    /// Sends a request about the open session; nothing before there is one.
    fn call_session(&self, call: Call, method: &str, mut params: Value) {
        let Some(session) = self.state().session.clone() else {
            return;
        };
        params["sessionId"] = session.into();
        self.call(call, method, params);
    }

    fn set_model(&self, id: &str) {
        self.call_session(
            Call::SetModel,
            "session/set_config_option",
            json!({ "configId": "model", "value": id }),
        );
    }
}

pub struct Client {
    link: Link,
    events: Receiver<AgentEvent>,
    child: Option<Child>,
}

impl Client {
    /// Starts the agent and opens a session. `wake` runs after each event.
    pub fn start(spec: AgentSpec, wake: impl Fn() + Send + 'static) -> Result<Client, AgentError> {
        let start = |e: std::io::Error| AgentError::Start(e.to_string());
        let mut command = Command::new(&spec.command);
        command.args(&spec.args);
        for name in &spec.unset {
            command.env_remove(name);
        }
        command
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&spec.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(start)?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return Err(AgentError::Start("no pipes to the agent".into()));
        };
        let connected = Client::connect(spec, BufReader::new(output), input, wake);
        match connected {
            Ok(mut client) => {
                client.child = Some(child);
                Ok(client)
            }
            Err(e) => {
                let _ = child.kill();
                Err(e)
            }
        }
    }

    /// A session over any pair of streams.
    fn connect(
        spec: AgentSpec,
        reader: impl BufRead + Send + 'static,
        mut writer: impl Write + Send + 'static,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Client, AgentError> {
        let start = |e: std::io::Error| AgentError::Start(e.to_string());
        let (out, outgoing) = mpsc::channel();
        let (events_tx, events) = mpsc::channel();
        std::thread::Builder::new()
            .name("agent-write".into())
            .spawn(move || {
                while let Ok(Out::Send(message)) = outgoing.recv() {
                    let mut line = message.to_string();
                    line.push('\n');
                    if writer.write_all(line.as_bytes()).is_err() || writer.flush().is_err() {
                        return;
                    }
                }
            })
            .map_err(start)?;
        let link = Link::new(out);
        let session = Session {
            link: link.clone(),
            spec,
            tools: HashMap::new(),
            emit: Box::new(move |event| {
                let _ = events_tx.send(event);
                wake();
            }),
        };
        std::thread::Builder::new()
            .name("agent-read".into())
            .spawn(move || session.run(reader))
            .map_err(start)?;
        Ok(Client {
            link,
            events,
            child: None,
        })
    }

    pub fn try_event(&self) -> Option<AgentEvent> {
        self.events.try_recv().ok()
    }

    /// Sends a message and starts a turn. `note` is ours, not the user's:
    /// what the agent should know that happened since the last turn.
    pub fn prompt(&self, text: &str, note: Option<&str>) {
        let block = |text: String| json!({ "type": "text", "text": text });
        let mut blocks = Vec::new();
        blocks.extend(note.map(|note| block(note.to_string())));
        blocks.push(block(not_a_command(text)));
        self.link
            .call_session(Call::Prompt, "session/prompt", json!({ "prompt": blocks }));
    }

    /// Stops the turn. `TurnDone` follows once the agent has stopped.
    pub fn cancel(&self) {
        let Some(session) = self.link.state().session.clone() else {
            return;
        };
        self.link.send(rpc::notification(
            "session/cancel",
            json!({ "sessionId": session }),
        ));
    }

    pub fn set_model(&self, id: &str) {
        self.link.set_model(id);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.link.out.send(Out::Close);
        let Some(mut child) = self.child.take() else {
            return;
        };
        // On a thread of its own: the agent takes a moment to end. When the
        // app itself quits, its end of the pipe closes with it.
        let _ = std::thread::Builder::new()
            .name("agent-reap".into())
            .spawn(move || {
                let deadline = Instant::now() + EXIT_GRACE;
                while Instant::now() < deadline {
                    if !matches!(child.try_wait(), Ok(None)) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                let _ = child.kill();
                let _ = child.wait();
            });
    }
}

/// `text` such that the agent never takes it for one of its own `/commands`:
/// a zero-width space in front. OpenCode trims an ordinary one.
fn not_a_command(text: &str) -> String {
    match text.trim_start().starts_with('/') {
        true => format!("\u{200B}{text}"),
        false => text.to_string(),
    }
}

/// The reader thread's side.
struct Session {
    link: Link,
    spec: AgentSpec,
    /// Each tool call's full name, by its id.
    tools: HashMap<String, String>,
    emit: Box<dyn Fn(AgentEvent) + Send>,
}

impl Session {
    fn run(mut self, mut reader: impl BufRead) {
        self.link.call(
            Call::Initialize,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false,
                },
                "clientInfo": { "name": self.spec.mcp.name, "version": "1" },
            }),
        );
        let error = loop {
            match rpc::read(&mut reader, rpc::MAX_LINE) {
                Ok(Some(message)) => {
                    if let Err(e) = self.take(message) {
                        break e;
                    }
                }
                Ok(None) => break AgentError::Stopped,
                Err(e) => break AgentError::Protocol(e),
            }
        };
        let _ = self.link.out.send(Out::Close);
        (self.emit)(AgentEvent::Failed(error));
    }

    fn take(&mut self, message: Incoming) -> Result<(), AgentError> {
        match message {
            Incoming::Request { id, method } => self.link.send(match method.as_str() {
                "session/request_permission" => {
                    rpc::reply(id, json!({ "outcome": { "outcome": "cancelled" } }))
                }
                _ => rpc::no_such_method(id, &method),
            }),
            Incoming::Notification { method, params } if method == "session/update" => {
                let ours = params.get("sessionId").and_then(Value::as_str)
                    == self.link.state().session.as_deref();
                if let (true, Some(update)) = (ours, params.get("update")) {
                    return self.update(update);
                }
            }
            Incoming::Notification { .. } => {}
            Incoming::Response { id, result } => {
                let call = self.link.state().pending.remove(&id);
                if let Some(call) = call {
                    return self.answered(call, result);
                }
            }
        }
        Ok(())
    }

    fn answered(&mut self, call: Call, result: Result<Value, String>) -> Result<(), AgentError> {
        let result = match (call, result) {
            (_, Ok(result)) => result,
            (Call::Prompt, Err(why)) => {
                (self.emit)(AgentEvent::TurnFailed(why));
                return Ok(());
            }
            (Call::SetModel, Err(why)) => {
                (self.emit)(AgentEvent::ModelRefused(why));
                return Ok(());
            }
            (Call::Initialize | Call::NewSession, Err(why)) => {
                return Err(AgentError::Protocol(why))
            }
        };
        match call {
            Call::Initialize => {
                let version = result
                    .pointer("/agentInfo/version")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                if !(self.spec.accepts)(version) {
                    return Err(AgentError::Version(version.into()));
                }
                self.link.call(
                    Call::NewSession,
                    "session/new",
                    new_session(&self.spec.cwd, &self.spec.mcp),
                );
            }
            Call::NewSession => {
                let session = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::Protocol("a session with no id".into()))?;
                self.link.state().session = Some(session.into());
                self.models(&result);
                (self.emit)(AgentEvent::Ready);
            }
            Call::Prompt => (self.emit)(AgentEvent::TurnDone {
                cancelled: result.get("stopReason").and_then(Value::as_str) == Some("cancelled"),
            }),
            Call::SetModel => self.models(&result),
        }
        Ok(())
    }

    /// Reports the model option in `holder`, and switches to the wanted
    /// model the first time it is on offer: Ollama's can come a moment after
    /// the session opens.
    fn models(&mut self, holder: &Value) {
        let Some((models, current)) = read_models(holder) else {
            return;
        };
        if let Some(wanted) = &self.spec.model {
            if models.iter().any(|m| m.id == *wanted) {
                if current.as_ref() != Some(wanted) {
                    self.link.set_model(wanted);
                }
                self.spec.model = None;
            }
        }
        (self.emit)(AgentEvent::Models { models, current });
    }

    fn update(&mut self, update: &Value) -> Result<(), AgentError> {
        let text = |key: &str| update.get(key).and_then(Value::as_str);
        match text("sessionUpdate") {
            Some("agent_message_chunk") => {
                if let Some(chunk) = update.pointer("/content/text").and_then(Value::as_str) {
                    (self.emit)(AgentEvent::Text {
                        message: text("messageId").unwrap_or_default().into(),
                        text: chunk.into(),
                    });
                }
            }
            Some("tool_call" | "tool_call_update") => {
                let id = text("toolCallId").unwrap_or_default().to_string();
                if let Some(name) = text("name") {
                    self.tools.insert(id.clone(), name.into());
                }
                let name = self.tools.get(&id).cloned().unwrap_or_default();
                let status = match text("status") {
                    Some("completed") => ToolStatus::Done,
                    Some("failed") => ToolStatus::Failed,
                    _ => ToolStatus::Running,
                };
                // One the agent refused itself is only a model's mistake.
                if !self.spec.mcp.owns(&name) {
                    return match status {
                        ToolStatus::Done => Err(AgentError::ForeignTool(name)),
                        ToolStatus::Running | ToolStatus::Failed => Ok(()),
                    };
                }
                let input = update
                    .get("rawInput")
                    .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()))
                    .cloned();
                (self.emit)(AgentEvent::Tool(ToolCall {
                    id,
                    tool: name[self.spec.mcp.name.len()..]
                        .trim_start_matches('_')
                        .to_string(),
                    status,
                    input,
                }));
            }
            Some("config_option_update") => self.models(update),
            _ => {}
        }
        Ok(())
    }
}

fn new_session(cwd: &Path, mcp: &McpServer) -> Value {
    let env: Vec<Value> = mcp
        .env
        .iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect();
    json!({
        "cwd": cwd,
        "mcpServers": [{
            "name": mcp.name,
            "command": mcp.command,
            "args": mcp.args,
            "env": env,
        }],
    })
}

fn read_models(holder: &Value) -> Option<(Vec<Model>, Option<String>)> {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_string);
    let option = holder
        .get("configOptions")?
        .as_array()?
        .iter()
        .find(|o| o.get("id").and_then(Value::as_str) == Some("model"))?;
    let models = option
        .get("options")?
        .as_array()?
        .iter()
        .filter_map(|o| {
            let id = text(o, "value")?;
            Some(Model {
                name: text(o, "name").unwrap_or_else(|| id.clone()),
                id,
            })
        })
        .collect();
    Some((models, text(option, "currentValue")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{PipeReader, PipeWriter};

    /// The agent's end of a session, played by the test.
    struct Fake {
        client: Client,
        from_client: BufReader<PipeReader>,
        to_client: PipeWriter,
    }

    impl Fake {
        fn new(model: Option<&str>) -> Fake {
            let (client_reads, to_client) = std::io::pipe().unwrap();
            let (from_client, client_writes) = std::io::pipe().unwrap();
            let spec = AgentSpec {
                command: "agent".into(),
                args: Vec::new(),
                env: Vec::new(),
                unset: Vec::new(),
                cwd: "/empty".into(),
                mcp: McpServer {
                    name: "photos",
                    command: "/bin/photos-mcp".into(),
                    args: vec!["--attach".into(), "7".into()],
                    env: vec![("TOKEN".into(), "secret".into())],
                },
                model: model.map(str::to_string),
                accepts: |v| v == "2.0.0",
            };
            let client =
                Client::connect(spec, BufReader::new(client_reads), client_writes, || {}).unwrap();
            Fake {
                client,
                from_client: BufReader::new(from_client),
                to_client,
            }
        }

        /// Past the handshake, with models `a` and `b` and `a` in use.
        fn open(model: Option<&str>) -> Fake {
            let mut fake = Fake::new(model);
            fake.answer("initialize", json!({"agentInfo": {"version": "2.0.0"}}));
            fake.answer(
                "session/new",
                json!({"sessionId": "s", "configOptions": models("a", &["a", "b"])}),
            );
            assert!(matches!(fake.event(), AgentEvent::Models { .. }));
            assert_eq!(fake.event(), AgentEvent::Ready);
            fake
        }

        /// What the client sent next, or null once it closed its end.
        fn sent(&mut self) -> Value {
            let mut line = String::new();
            self.from_client.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap_or_default()
        }

        fn say(&mut self, message: Value) {
            writeln!(self.to_client, "{message}").unwrap();
        }

        fn update(&mut self, update: Value) {
            self.say(rpc::notification(
                "session/update",
                json!({"sessionId": "s", "update": update}),
            ));
        }

        /// Checks the next request is `method`, answers it, and returns it.
        fn answer(&mut self, method: &str, result: Value) -> Value {
            let request = self.sent();
            assert_eq!(request["method"], method);
            self.say(rpc::reply(request["id"].clone(), result));
            request
        }

        fn event(&self) -> AgentEvent {
            self.client
                .events
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
        }
    }

    fn models(current: &str, all: &[&str]) -> Value {
        let options: Vec<Value> = all.iter().map(|m| json!({"value": m, "name": m})).collect();
        json!([{"id": "model", "currentValue": current, "options": options}])
    }

    fn tool(name: &str, status: &str) -> Value {
        json!({"sessionUpdate": "tool_call", "toolCallId": "1", "name": name, "status": status})
    }

    #[test]
    fn the_session_gets_the_mcp_server_with_its_token_in_the_environment() {
        let mut fake = Fake::new(None);
        fake.answer("initialize", json!({"agentInfo": {"version": "2.0.0"}}));
        let request = fake.sent();
        assert_eq!(
            request["params"],
            json!({
                "cwd": "/empty",
                "mcpServers": [{
                    "name": "photos",
                    "command": "/bin/photos-mcp",
                    "args": ["--attach", "7"],
                    "env": [{"name": "TOKEN", "value": "secret"}],
                }],
            })
        );
    }

    #[test]
    fn an_unchecked_version_gets_no_session() {
        let mut fake = Fake::new(None);
        fake.answer("initialize", json!({"agentInfo": {"version": "3.0.0"}}));
        assert_eq!(
            fake.event(),
            AgentEvent::Failed(AgentError::Version("3.0.0".into()))
        );
        assert_eq!(fake.sent(), Value::Null, "the client hung up");
    }

    #[test]
    fn a_turn_streams_text_and_tool_calls_and_ends() {
        let mut fake = Fake::open(None);
        fake.client.prompt("hi", Some("note"));
        let prompt = fake.sent();
        assert_eq!(prompt["params"]["prompt"][0]["text"], "note");
        assert_eq!(prompt["params"]["prompt"][1]["text"], "hi");
        fake.update(tool("photos_run_command", "pending"));
        fake.update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "1", "status": "completed",
            "rawInput": {"id": "photo.rate"},
        }));
        fake.update(json!({
            "sessionUpdate": "agent_message_chunk", "messageId": "m", "content": {"text": "ok"},
        }));
        fake.say(rpc::reply(
            prompt["id"].clone(),
            json!({"stopReason": "end_turn"}),
        ));
        let call = |status, input| {
            AgentEvent::Tool(ToolCall {
                id: "1".into(),
                tool: "run_command".into(),
                status,
                input,
            })
        };
        assert_eq!(fake.event(), call(ToolStatus::Running, None));
        assert_eq!(
            fake.event(),
            call(ToolStatus::Done, Some(json!({"id": "photo.rate"})))
        );
        assert_eq!(
            fake.event(),
            AgentEvent::Text {
                message: "m".into(),
                text: "ok".into()
            }
        );
        assert_eq!(fake.event(), AgentEvent::TurnDone { cancelled: false });
    }

    #[test]
    fn a_foreign_tool_that_ran_ends_the_session_and_a_refused_one_does_not() {
        let mut fake = Fake::open(None);
        fake.update(tool("shell", "failed"));
        fake.update(tool("photosynth_run", "completed"));
        assert_eq!(
            fake.event(),
            AgentEvent::Failed(AgentError::ForeignTool("photosynth_run".into()))
        );
        assert_eq!(fake.sent(), Value::Null, "the client hung up");
    }

    #[test]
    fn every_permission_request_is_refused() {
        let mut fake = Fake::open(None);
        fake.say(rpc::request(
            90,
            "session/request_permission",
            json!({"sessionId": "s", "options": [{"optionId": "once", "kind": "allow_once"}]}),
        ));
        let reply = fake.sent();
        assert_eq!(reply["id"], 90);
        assert_eq!(reply["result"]["outcome"]["outcome"], "cancelled");
        fake.say(rpc::request(91, "fs/read_text_file", json!({})));
        assert_eq!(fake.sent()["error"]["code"], -32601);
    }

    #[test]
    fn a_cancelled_turn_and_a_refused_one_leave_the_session_open() {
        let mut fake = Fake::open(None);
        fake.client.prompt("hi", None);
        let prompt = fake.sent();
        fake.client.cancel();
        assert_eq!(fake.sent()["method"], "session/cancel");
        fake.say(rpc::reply(
            prompt["id"].clone(),
            json!({"stopReason": "cancelled"}),
        ));
        assert_eq!(fake.event(), AgentEvent::TurnDone { cancelled: true });
        fake.client.prompt("again", None);
        let id = fake.sent()["id"].clone();
        fake.say(json!({"id": id, "error": {"code": 1, "message": "limit reached"}}));
        assert_eq!(fake.event(), AgentEvent::TurnFailed("limit reached".into()));
        fake.client.prompt("and again", None);
        assert_eq!(fake.sent()["method"], "session/prompt");
    }

    #[test]
    fn the_saved_model_is_chosen_once_it_is_on_offer() {
        let mut fake = Fake::open(Some("late"));
        fake.update(json!({
            "sessionUpdate": "config_option_update",
            "configOptions": models("a", &["a", "late"]),
        }));
        let request = fake.answer(
            "session/set_config_option",
            json!({"configOptions": models("late", &["a", "late"])}),
        );
        assert_eq!(request["params"]["value"], "late");
        assert!(matches!(fake.event(), AgentEvent::Models { .. }));
        assert!(matches!(
            fake.event(),
            AgentEvent::Models { current: Some(m), .. } if m == "late"
        ));
    }

    #[test]
    fn a_crash_and_a_broken_line_end_the_session() {
        let fake = Fake::open(None);
        let Fake {
            client, to_client, ..
        } = fake;
        drop(to_client);
        let next = |client: &Client| client.events.recv_timeout(Duration::from_secs(10));
        assert_eq!(next(&client), Ok(AgentEvent::Failed(AgentError::Stopped)));

        let mut fake = Fake::open(None);
        writeln!(fake.to_client, "{{\"id\":").unwrap();
        assert!(matches!(
            fake.event(),
            AgentEvent::Failed(AgentError::Protocol(_))
        ));
    }

    #[test]
    fn a_message_that_starts_with_a_slash_is_not_sent_as_a_command() {
        for text in ["/init", "  /goal x"] {
            assert!(!not_a_command(text).trim().starts_with('/'), "{text}");
        }
        assert_eq!(not_a_command("1/2 stop brighter"), "1/2 stop brighter");
    }
}
