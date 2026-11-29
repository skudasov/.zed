//! Every run records raw log lines to `recordings/<ns>-<unix secs>.tsv`, one per row:
//! `<unix ms>\t<pod>\t<container>\t<line>`.

use std::fs::File;
use std::io::{LineWriter, Write};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub type Recorder = Arc<Mutex<LineWriter<File>>>;

/// Creates `recordings/<ns>-<unix secs>.tsv`.
pub fn recorder(ns: &str) -> anyhow::Result<(Recorder, String)> {
    std::fs::create_dir_all("recordings")?;
    let path = format!("recordings/{ns}-{}.tsv", now_ms() / 1000);
    Ok((Arc::new(Mutex::new(LineWriter::new(File::create(&path)?))), path))
}

/// Appends one line and returns the timestamp it was recorded with.
pub fn record(rec: &Recorder, pod: &str, container: &str, line: &str) -> u64 {
    let ts = now_ms();
    if let Err(e) = writeln!(rec.lock().unwrap(), "{ts}\t{pod}\t{container}\t{line}") {
        eprintln!("recording: {e}");
    }
    ts
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}
