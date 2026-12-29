use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    time::Duration,
};
struct Client {
    child: Child,
    input: Option<ChildStdin>,
    output: Receiver<Value>,
}
impl Client {
    fn start(state: &std::path::Path, index: &std::path::Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_winfinder-mcp"))
            .args([
                "--state-file",
                state.to_str().unwrap(),
                "--index-dir",
                index.to_str().unwrap(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let out = child.stdout.take().unwrap();
        let (tx, output) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let line = line.unwrap();
                tx.send(serde_json::from_str(&line).expect("stdout must contain only JSON-RPC"))
                    .unwrap();
            }
        });
        Self {
            child,
            input,
            output,
        }
    }
    fn send(&mut self, message: Value) {
        writeln!(self.input.as_mut().unwrap(), "{message}").unwrap();
        self.input.as_mut().unwrap().flush().unwrap();
    }
    fn read(&self) -> Value {
        self.output
            .recv_timeout(Duration::from_secs(30))
            .expect("server response")
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.input.take();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if self.child.try_wait().unwrap().is_some() {
                break;
            }
            if std::time::Instant::now() > until {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
#[test]
fn protocol_negotiation_read_only_catalog_and_parallel_requests() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state.json");
    std::fs::write(&state, "{\"search_folders\":[]}").unwrap();
    let index = temp.path().join("absent-index");
    let mut client = Client::start(&state, &index);
    client.send(json!({"jsonrpc":"2.0","id":0,"method":"tools/list"}));
    assert_eq!(client.read()["error"]["code"], -32002);
    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance-test","version":"1"}}}));
    let response = client.read();
    assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
    assert!(
        response["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("citation")
    );
    client.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let response = client.read();
    let tools = response["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 3);
    assert!(
        tools
            .iter()
            .all(|tool| tool["annotations"]["readOnlyHint"] == true)
    );
    let search = tools.iter().find(|t| t["name"] == "search").unwrap();
    assert!(
        search["inputSchema"]["properties"]["kind"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("folders"))
    );
    assert_eq!(search["inputSchema"]["properties"]["limit"]["maximum"], 50);
    assert!(search["inputSchema"]["properties"]["filters"]["properties"]["date_field"].is_object());
    client.send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search","arguments":{"query":"a","limit":100}}}));
    let error = client.read();
    assert_eq!(error["result"]["isError"], true);
    assert!(
        error["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("limit")
    );
    assert!(
        error["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("50")
    );
    for id in 10..26 {
        client.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"get_status","arguments":{}}}));
    }
    let mut ids = std::collections::HashSet::new();
    for _ in 10..26 {
        let response = client.read();
        assert_eq!(response["result"]["isError"], false);
        assert_eq!(
            response["result"]["structuredContent"]["mode"],
            "read_only_last_index"
        );
        assert!(ids.insert(response["id"].as_u64().unwrap()));
    }
    assert_eq!(ids.len(), 16);
    client.send(json!({"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"read_source","arguments":{"source_id":"forged","path":"C:\\Windows\\secret"}}}));
    assert_eq!(client.read()["result"]["isError"], true);
    client.send(json!({"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"search","arguments":{"query":"anything","limit":10000}}}));
    assert_eq!(client.read()["result"]["isError"], true);
    assert!(
        !index.exists(),
        "reader must not create an index, lock, watcher snapshot or cache"
    );
}
