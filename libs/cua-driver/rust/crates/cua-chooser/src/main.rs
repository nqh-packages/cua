// SPDX-License-Identifier: MIT

//! `cua-chooser <model.litertlm> <library dir> <cache dir>`
//!
//! Loads the model, writes `{"ready":true,"load_ms":n}`, then answers one
//! JSON line per JSON line until stdin closes:
//! `{"task":"click Save","elements":[{"role":"AXButton","label":"Save"}]}`.
//! No network, no files beyond the three paths.

mod choose;
mod litert;

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use serde::Deserialize;
use serde_json::{json, Value};

use choose::{choose, Element, ModelScorer};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    task: String,
    elements: Vec<Element>,
}

fn answer(scorer: &mut ModelScorer, line: &str) -> Value {
    let request: Request = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => return json!({ "error": format!("bad request: {error}") }),
    };
    match choose(scorer, &request.elements, &request.task) {
        Ok(choice) => json!(choice),
        Err(error) => json!({ "error": error }),
    }
}

/// The runtime logs to fd 1. Keep the real stdout for replies and point fd 1
/// at stderr before the library loads.
fn take_stdout() -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsFd, AsRawFd};
    extern "C" {
        fn dup2(from: i32, to: i32) -> i32;
    }
    let replies = std::io::stdout().as_fd().try_clone_to_owned()?;
    if unsafe { dup2(std::io::stderr().as_raw_fd(), std::io::stdout().as_raw_fd()) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(replies.into())
}

fn run() -> Result<(), String> {
    let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [model, libraries, cache] = paths.as_slice() else {
        return Err("usage: cua-chooser <model.litertlm> <library dir> <cache dir>".into());
    };
    let mut replies = take_stdout().map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut scorer = ModelScorer::new(litert::Engine::load(model, libraries, cache)?);
    let mut reply = |value: Value| {
        writeln!(replies, "{value}")
            .and_then(|()| replies.flush())
            .map_err(|error| error.to_string())
    };
    reply(json!({ "ready": true, "load_ms": started.elapsed().as_millis() as u64 }))?;
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|error| error.to_string())?;
        if !line.trim().is_empty() {
            reply(answer(&mut scorer, &line))?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cua-chooser: {error}");
            ExitCode::FAILURE
        }
    }
}
