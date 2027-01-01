//! A client of the windowless Splice at the other end of its standard input and output.

use std::io::{BufReader, Read, Write};
use std::sync::mpsc::{Receiver, Sender, channel};

use serde_json::{Value, json};

/// What a tool said: read, if it is JSON.
pub fn told(result: &Value) -> Result<Value, String> {
    let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("no text in {result}")).to_string();
    if result["isError"] == true { Err(text) } else { Ok(serde_json::from_str(&text).unwrap_or(json!(text))) }
}

/// Its far end is a channel: what a program reads and writes.
pub struct Pipe(Receiver<Vec<u8>>, Vec<u8>);

impl Read for Pipe {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        if self.1.is_empty() {
            self.1 = self.0.recv().unwrap_or_default();
        }
        let n = self.1.len().min(to.len());
        to[..n].copy_from_slice(&self.1[..n]);
        self.1.drain(..n);
        Ok(n)
    }
}

pub struct Into(Sender<Vec<u8>>);

impl Write for Into {
    fn write(&mut self, from: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(from.to_vec());
        Ok(from.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A client at the other end of standard input and output.
pub struct Client {
    to: Into,
    from: BufReader<Pipe>,
    n: u64,
}

impl Client {
    pub fn new() -> (Client, BufReader<Pipe>, Into) {
        let ((a, b), (c, d)) = (channel(), channel());
        (
            Client { to: Into(a), from: BufReader::new(Pipe(d, Vec::new())), n: 0 },
            BufReader::new(Pipe(b, Vec::new())),
            Into(c),
        )
    }

    pub fn say(&mut self, m: &Value) {
        writeln!(self.to, "{m}").unwrap();
    }

    /// Several tools at once, before the first answer; what they said.
    pub fn call_all(&mut self, calls: &[(&str, Value)]) -> Vec<Result<Value, String>> {
        let first = self.n + 1;
        let mut all = String::new();
        for (name, args) in calls {
            self.n += 1;
            let params = json!({ "name": name, "arguments": args });
            all +=
                &format!("{}\n", json!({ "jsonrpc": "2.0", "id": self.n, "method": "tools/call", "params": params }));
        }
        self.to.write_all(all.as_bytes()).unwrap();
        let mut got: Vec<Value> = calls.iter().map(|_| self.hear()).collect();
        got.sort_by_key(|v| v["id"].as_u64());
        assert_eq!(got[0]["id"], first);
        got.iter().map(|v| told(&v["result"])).collect()
    }

    pub fn hear(&mut self) -> Value {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut self.from, &mut line).expect("a line");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }

    pub fn ask(&mut self, method: &str, params: Value) -> Value {
        self.n += 1;
        self.say(&json!({ "jsonrpc": "2.0", "id": self.n, "method": method, "params": params }));
        let v = self.hear();
        assert_eq!(v["id"], self.n);
        v
    }

    pub fn call(&mut self, name: &str, args: Value) -> Result<Value, String> {
        told(&self.ask("tools/call", json!({ "name": name, "arguments": args }))["result"])
    }
}
