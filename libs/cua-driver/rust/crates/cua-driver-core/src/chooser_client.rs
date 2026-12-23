// SPDX-License-Identifier: MIT

//! The `cua-chooser` worker: one process, shared by every session, holding
//! the local model that picks an element for a request.
//!
//! It runs outside the daemon because its runtime is a nightly build and the
//! loaded model takes about 3.3 GB. It starts with the first request and
//! stops after [`IDLE_TTL`] without one.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

/// 99 % of driver calls on the reference Mac follow the previous one within a
/// minute (34 274 calls, 30 days to 23 Dec 2026); a reload takes 3.6 to 7.0 s.
const IDLE_TTL: Duration = Duration::from_secs(60);
/// The first start after an OS or model update compiles the graph.
const START_TIMEOUT: Duration = Duration::from_secs(120);
const REPLY_TIMEOUT: Duration = Duration::from_secs(20);
/// Added per page of candidates; a page takes about 0.25 s.
const PAGE_TIMEOUT: Duration = Duration::from_secs(1);
const PAGE: usize = 51;
/// Longest wait for requests ahead of this one.
const QUEUE_TIMEOUT: Duration = Duration::from_secs(20);
const MODEL_FILE: &str = "gemma-4-E2B-skyfall_coreai_4k.litertlm";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Candidate {
    pub role: String,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Choice {
    pub index: Option<usize>,
    pub confidence: f64,
    pub agreed: bool,
    pub rounds: u64,
    pub model_ms: u64,
    /// Set by the client: time this request waited for the model to load.
    #[serde(default)]
    pub load_ms: u64,
}

#[async_trait]
pub trait Chooser: Send + Sync {
    async fn choose(&self, task: &str, candidates: &[Candidate]) -> Result<Choice, String>;
}

struct Worker {
    _child: Child,
    requests: ChildStdin,
    replies: Lines<BufReader<ChildStdout>>,
}

impl Worker {
    async fn start(command: &mut Command) -> Result<Self, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| format!("could not start cua-chooser: {error}"))?;
        let requests = child.stdin.take().expect("stdin is piped");
        let replies = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
        let mut worker = Self {
            _child: child,
            requests,
            replies,
        };
        let ready = worker.reply(START_TIMEOUT).await?;
        if ready["ready"] != true {
            return Err(format!("cua-chooser did not get ready: {ready}"));
        }
        Ok(worker)
    }

    async fn reply(&mut self, timeout: Duration) -> Result<Value, String> {
        let line = tokio::time::timeout(timeout, self.replies.next_line())
            .await
            .map_err(|_| format!("cua-chooser did not answer within {} s", timeout.as_secs()))?
            .map_err(|error| format!("cua-chooser: {error}"))?
            .ok_or("cua-chooser exited; its log is ~/.cua-driver/act/chooser.log")?;
        serde_json::from_str(&line).map_err(|error| format!("cua-chooser sent bad JSON: {error}"))
    }

    async fn ask(&mut self, request: &Value, timeout: Duration) -> Result<Choice, String> {
        self.requests
            .write_all(format!("{request}\n").as_bytes())
            .await
            .map_err(|error| format!("cua-chooser is gone: {error}"))?;
        let reply = self.reply(timeout).await?;
        if let Some(error) = reply["error"].as_str() {
            return Err(format!("cua-chooser: {error}"));
        }
        serde_json::from_value(reply).map_err(|error| format!("cua-chooser: {error}"))
    }
}

type Launch = dyn Fn() -> Result<Command, String> + Send + Sync;

pub struct ChooserClient {
    launch: Box<Launch>,
    worker: Arc<Mutex<Option<Worker>>>,
    requests: Arc<AtomicU64>,
    idle_ttl: Duration,
    queue_timeout: Duration,
}

impl ChooserClient {
    /// The worker beside this executable, with the model and runtime that
    /// `install-chooser` put in `~/.cua-driver/act`.
    pub fn installed() -> Self {
        Self::new(Box::new(installed_command), IDLE_TTL)
    }

    fn new(launch: Box<Launch>, idle_ttl: Duration) -> Self {
        Self {
            launch,
            worker: Arc::default(),
            requests: Arc::default(),
            idle_ttl,
            queue_timeout: QUEUE_TIMEOUT,
        }
    }

    /// Stops the worker unless a request after `request` took it.
    fn stop_when_idle(&self, request: u64) {
        let (worker, requests, ttl) = (self.worker.clone(), self.requests.clone(), self.idle_ttl);
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            let mut worker = worker.lock().await;
            if requests.load(Ordering::SeqCst) == request {
                worker.take();
            }
        });
    }
}

#[async_trait]
impl Chooser for ChooserClient {
    async fn choose(&self, task: &str, candidates: &[Candidate]) -> Result<Choice, String> {
        let request = json!({ "task": task, "elements": candidates });
        let mut slot = tokio::time::timeout(self.queue_timeout, self.worker.lock())
            .await
            .map_err(|_| "cua-chooser is busy with other requests")?;
        // Counted while the slot is held, so an idle timer waiting for it
        // sees this request and leaves the worker alone.
        let number = self.requests.fetch_add(1, Ordering::SeqCst) + 1;
        let started = Instant::now();
        // Out of the slot while it works: a failed, timed-out or cancelled
        // request drops the worker, so its late reply can never answer the
        // next request.
        let (mut worker, load_ms) = match slot.take() {
            Some(worker) => (worker, 0),
            None => {
                let worker = Worker::start(&mut (self.launch)()?).await?;
                (worker, started.elapsed().as_millis() as u64)
            }
        };
        let choice = worker
            .ask(
                &request,
                REPLY_TIMEOUT + PAGE_TIMEOUT * (candidates.len() / PAGE) as u32,
            )
            .await?;
        *slot = Some(worker);
        drop(slot);
        self.stop_when_idle(number);
        Ok(Choice { load_ms, ..choice })
    }
}

/// Where `install-chooser` puts the model and `act` keeps its log.
pub fn act_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(".cua-driver/act"))
}

fn installed_command() -> Result<Command, String> {
    let act = act_dir().ok_or("$HOME is not set")?;
    let (model, libraries) = (act.join("models").join(MODEL_FILE), act.join("runtime/lib"));
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| error.to_string())?
        .with_file_name("cua-chooser");
    for path in [&executable, &model, &libraries] {
        if !path.exists() {
            return Err(format!(
                "{} is missing; run ~/.agents/skills/computer-use/scripts/install-chooser",
                path.display()
            ));
        }
    }
    let log = std::fs::File::create(act.join("chooser.log")).map_err(|error| error.to_string())?;
    let mut command = Command::new(executable);
    command
        .arg(model)
        .arg(libraries)
        .arg(act.join("cache"))
        .stderr(log);
    Ok(command)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn client(script: &'static str, idle_ttl: Duration) -> ChooserClient {
        ChooserClient::new(
            Box::new(move || {
                let mut command = Command::new("/bin/sh");
                command.arg("-c").arg(script);
                Ok(command)
            }),
            idle_ttl,
        )
    }

    /// Answers with its own pid as the index, so a test can tell workers apart.
    const ANSWERS: &str = r#"echo '{"ready":true}'; while read -r l; do echo "{\"index\":$$,\"confidence\":1,\"agreed\":true,\"rounds\":2,\"model_ms\":1}"; done"#;
    /// Never answers a request.
    const HANGS: &str = r#"echo '{"ready":true}'; read -r l; sleep 60"#;

    #[tokio::test]
    async fn one_worker_serves_requests_until_it_is_idle() {
        let client = client(ANSWERS, Duration::from_millis(150));
        let first = client.choose("a", &[]).await.unwrap();
        let second = client.choose("b", &[]).await.unwrap();
        assert_eq!(first.index, second.index);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(client.worker.lock().await.is_none());
        assert_ne!(client.choose("c", &[]).await.unwrap().index, first.index);
    }

    #[tokio::test]
    async fn a_cancelled_request_takes_its_worker_with_it() {
        let client = client(HANGS, IDLE_TTL);
        let cancelled =
            tokio::time::timeout(Duration::from_millis(300), client.choose("a", &[])).await;
        assert!(cancelled.is_err());
        assert!(client.worker.lock().await.is_none());
    }

    #[tokio::test]
    async fn a_request_behind_a_stuck_one_gives_up_and_leaves_it_alone() {
        let mut client = client(HANGS, IDLE_TTL);
        client.queue_timeout = Duration::from_millis(100);
        let client = Arc::new(client);
        let ahead = client.clone();
        let ahead = tokio::spawn(async move { ahead.choose("a", &[]).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let error = client.choose("b", &[]).await.unwrap_err();
        assert!(error.contains("busy"), "{error}");
        assert!(!ahead.is_finished());
        ahead.abort();
    }

    /// Answers task `n` with index `n` after 30 ms; task 0 kills it.
    const ECHOES: &str = r#"echo '{"ready":true}'; while read -r l; do n=${l##*\"task\":\"}; n=${n%%\"*}; [ "$n" = 0 ] && exit 1; sleep 0.03; echo "{\"index\":$n,\"confidence\":1,\"agreed\":true,\"rounds\":2,\"model_ms\":1}"; done"#;

    /// Any order of answered, cancelled, failed and overlapping requests:
    /// each answer belongs to its own request and no worker outlives the idle
    /// time.
    #[tokio::test(flavor = "multi_thread")]
    async fn answers_never_cross_and_the_worker_never_leaks() {
        for seed in 1..=5_u64 {
            let client = Arc::new(client(ECHOES, Duration::from_millis(80)));
            let mut state = seed;
            let mut draw = |below: u64| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                (state >> 33) % below
            };
            let mut running = Vec::new();
            for task in 1..=12_u64 {
                let (kind, gap) = (draw(5), draw(3) * 50);
                let client = client.clone();
                running.push(tokio::spawn(async move {
                    match kind {
                        0 => assert!(client.choose("0", &[]).await.is_err()),
                        1 => {
                            let brief = Duration::from_millis(15);
                            let _ =
                                tokio::time::timeout(brief, client.choose(&task.to_string(), &[]))
                                    .await;
                        }
                        _ => assert_eq!(
                            client.choose(&task.to_string(), &[]).await.unwrap().index,
                            Some(task as usize)
                        ),
                    }
                }));
                tokio::time::sleep(Duration::from_millis(gap)).await;
            }
            for request in running {
                request.await.unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(client.worker.lock().await.is_none(), "seed {seed} leaked");
        }
    }

    #[tokio::test]
    async fn a_worker_that_dies_is_an_error_and_not_a_choice() {
        let error = client("exit 3", IDLE_TTL)
            .choose("a", &[])
            .await
            .unwrap_err();
        assert!(error.contains("exited"), "{error}");
    }
}
