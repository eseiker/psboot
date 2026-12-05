//! QEMU's monitor protocol: a JSON object per line.

use crate::Result;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

pub struct Qmp(BufReader<UnixStream>);

impl Qmp {
    pub fn connect(path: &str) -> Result<Qmp> {
        let mut q = Qmp(BufReader::new(crate::connect(path)?));
        q.line()?;
        q.cmd("qmp_capabilities", json!({}))?;
        Ok(q)
    }

    fn line(&mut self) -> Result<Value> {
        let mut l = String::new();
        match self.0.read_line(&mut l) {
            Ok(0) => Err("QMP: QEMU is gone".into()),
            Ok(_) => serde_json::from_str(&l).map_err(|e| format!("QMP: {e}")),
            Err(e) => Err(format!("QMP: {e}")),
        }
    }

    /// The reply, skipping events; Err for an error reply.
    pub fn cmd(&mut self, c: &str, args: Value) -> Result<Value> {
        let mut s = self.0.get_ref();
        writeln!(s, "{}", json!({"execute": c, "arguments": args})).map_err(|e| format!("QMP: {e}"))?;
        loop {
            let r = self.line()?;
            if let Some(e) = r.get("error") {
                return Err(format!("QMP {c}: {e}"));
            }
            if let Some(v) = r.get("return") {
                return Ok(v.clone());
            }
        }
    }

    /// A key by QEMU's name for it, or several held together: ctrl-x; powerdown: the ACPI power button.
    pub fn key(&mut self, qcodes: &str) -> Result {
        if qcodes == "powerdown" {
            return self.cmd("system_powerdown", json!({})).map(drop);
        }
        let keys: Vec<Value> = qcodes.split('-').map(|k| json!({"type": "qcode", "data": k})).collect();
        self.cmd("send-key", json!({"keys": keys})).map(drop)
    }
}
