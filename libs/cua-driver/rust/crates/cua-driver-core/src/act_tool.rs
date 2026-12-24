// SPDX-License-Identifier: MIT

//! `act`: click a control the caller names in words, in one call.
//!
//! It reads the window, lets the local model ([`crate::chooser_client`]) pick
//! the control, and clicks it through `run_steps`, so session, policy,
//! approval, stale-token and foreground rules are the ones a direct click
//! has. It clicks only when the model picks the same single control from two
//! orderings of the list. Otherwise nothing is clicked and the caller gets
//! the controls it would have had to read next.
//!
//! Each request adds a line to a log on this Mac: the name asked for, the
//! control picked and the timings. It is how wrong picks are found later.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Map, Value};
use tokio::time::Instant;

use crate::{
    batch_tools::{
        locate::{self, Locator, Read, Window},
        MAX_BATCH_MS, RUN_STEPS_TOOL,
    },
    chooser_client::{Candidate, Choice, Chooser},
    local_log,
    protocol::{Content, ToolResult},
    tool::{RegistrySlot, Tool, ToolDef, ToolRegistry},
    window_state_view::DEFAULT_MAX_ELEMENTS,
};

pub const ACT_TOOL: &str = "act";
/// The label length the model was trained on.
const LABEL_CHARS: usize = 80;
const PRESS_ACTIONS: &[&str] = &["AXPress", "AXOpen", "AXPick", "AXConfirm"];
/// Clickable without a press action: a click focuses or selects them.
const CLICK_ROLES: &[&str] = &[
    "AXTextField",
    "AXTextArea",
    "AXComboBox",
    "AXSearchField",
    "AXRow",
    "AXCell",
];

/// Before a window that could not be read in full is read once more.
const REREAD_PAUSE: Duration = Duration::from_millis(500);

pub struct ActTool {
    registry: RegistrySlot,
    chooser: Arc<dyn Chooser>,
    log: Option<PathBuf>,
    /// One request at a time per app, by pid.
    turns: std::sync::Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
}

impl ActTool {
    pub fn new(registry: RegistrySlot, chooser: Arc<dyn Chooser>, log: Option<PathBuf>) -> Self {
        Self {
            registry,
            chooser,
            log,
            turns: Default::default(),
        }
    }

    fn record(&self, wanted: &Value, result: &ToolResult) {
        let (Some(path), Some(report)) = (&self.log, &result.structured_content) else {
            return;
        };
        let mut line = json!({
            "at": local_log::unix_seconds(),
            "wanted": wanted,
            "app": report["window"]["app"],
        });
        for key in [
            "control",
            "clicked",
            "ok",
            "reason",
            "code",
            "confidence",
            "agreed",
            "rounds",
            "listed",
            "ms",
        ] {
            line[key] = report[key].clone();
        }
        local_log::append(path, &line);
    }
}

static DEF: OnceLock<ToolDef> = OnceLock::new();

#[async_trait]
impl Tool for ActTool {
    fn def(&self) -> &ToolDef {
        DEF.get_or_init(|| ToolDef {
            name: ACT_TOOL.into(),
            description: "Click one control you name in words, without reading the window first: a local \
                model reads it, picks the control, clicks it and returns what changed (about 1 s, or about 5 s after a minute without requests). \
                Name the control as it is shown (\"Save\", \"the Reply button\", \"the search field\"), \
                not the goal (\"empty the trash\").\n\
                \n\
                `clicked:true` names the `control` it clicked; check that it is the one you meant. \
                `clicked:false` means nothing was clicked: `reason` is none, unread (the window could \
                not be read in full, so look with a `query` or try again), unsure, several or unavailable, and `controls` \
                lists what is there, so click by element_token next. \
                For example, {\"click\":\"the Reply button\",\"app\":\"Mail\",\"expect\":[{\"name\":\"Send\"}]}"
                .into(),
            input_schema: json!({
                "type": "object",
                "required": ["click"],
                "properties": {
                    "click": { "type": "string", "description": "The control to click, named as it is shown." },
                    "app": { "type": "string", "description": "App name or bundle id; its frontmost window is used." },
                    "window": { "type": "string", "description": "Window title substring." },
                    "pid": { "type": "integer", "description": "Process id, instead of `app`." },
                    "window_id": { "type": "integer", "description": "Exact window, with `pid`." },
                    "expect": { "type": "array", "maxItems": 4, "items": { "type": "object" }, "description": "Checks that must hold after the click, as in run_steps." },
                    "delivery_mode": { "type": "string", "enum": ["background", "foreground"], "description": "As in click. Default background." },
                    "session": crate::tool_schema::session_schema()
                },
                "additionalProperties": false
            }),
            read_only: false,
            destructive: true,
            idempotent: false,
            open_world: true,
        })
    }

    async fn invoke(&self, args: Value) -> ToolResult {
        let Some(registry) = self.registry.lock().unwrap().upgrade() else {
            return ToolResult::error("act is not available: registry not initialised yet.");
        };
        let wanted = args["click"].clone();
        let result = self
            .act(&registry, args)
            .await
            .unwrap_or_else(|(code, message)| {
                ToolResult::error(format!("act: {message}"))
                    .with_structured(json!({ "clicked": false, "code": code, "message": message }))
            });
        self.record(&wanted, &result);
        result
    }
}

/// One clickable row: what the model reads and the token that clicks it.
struct Control {
    candidate: Candidate,
    token: String,
    frame: Value,
}

impl Control {
    fn describe(&self) -> String {
        format!("{} \"{}\"", self.candidate.role, self.candidate.label)
    }
}

type Failure = (&'static str, String);

impl ActTool {
    async fn act(&self, registry: &ToolRegistry, args: Value) -> Result<ToolResult, Failure> {
        let started = Instant::now();
        let mut args = match args {
            Value::Object(args) => args,
            _ => Map::new(),
        };
        let wanted = args
            .get("click")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|wanted| !wanted.is_empty())
            .ok_or(("invalid_args", "`click` must name a control".to_owned()))?
            .to_owned();
        let session = args
            .get("_public_session_label")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let (spec, _) =
            locate::take_selector(&mut args).map_err(|message| ("invalid_args", message))?;
        // The baseline read makes the end observation a diff of this click.
        let locator = Locator::new(
            registry,
            session.clone(),
            started + Duration::from_millis(MAX_BATCH_MS),
        )
        .with_observe_baseline(DEFAULT_MAX_ELEMENTS as u64);
        let miss = |miss: locate::Miss| (miss.code, miss.message);
        // The topmost surface can be one the app exposes no controls for, such
        // as the backing window macOS draws behind an alert, or a context
        // menu that its parent window lists: read on below it.
        let mut windows = match spec.exact() {
            Some(_) => vec![locator.window(&spec).await.map_err(miss)?],
            None => locator.listed_windows(&spec).await.map_err(miss)?,
        }
        .into_iter();
        let mut window = windows
            .next()
            .expect("a window lookup never comes back empty");
        // Each read replaces the tokens of the one before it, so two requests
        // on one app take turns.
        let turn = self.turn(window.pid);
        let _turn = turn.lock().await;
        let mut report = json!({ "clicked": false, "ms": {} });
        let mut patient = true;
        loop {
            let reading = Instant::now();
            let read = locator.read(&window).await.map_err(miss)?;
            if read
                .incomplete
                .as_deref()
                .is_some_and(|why| why.contains("ax_window_unresolved"))
            {
                if let Some(below) =
                    windows.find(|below| below.on_screen && below.pid == window.pid)
                {
                    window = below;
                    continue;
                }
            }
            let controls = controls(&read);
            report["window"] = window.to_json();
            if let Some(report) = report.as_object_mut() {
                report.remove("error");
            }
            report["ms"]["read"] = json!(reading.elapsed().as_millis() as u64);
            let control = match self.pick(&read, &controls, &wanted, &mut report).await {
                Ok(chosen) => &controls[chosen],
                // An app that was idle or busy often answers the second time.
                Err(("unread", _)) if patient => {
                    patient = false;
                    tokio::time::sleep(REREAD_PAUSE).await;
                    continue;
                }
                Err((reason, shown)) => {
                    return Ok(hand_back(
                        report,
                        reason,
                        shown.into_iter().map(|at| &controls[at]),
                        &wanted,
                        started,
                    ))
                }
            };
            report["control"] = json!(control.describe());

            let clicking = Instant::now();
            let result = registry
                .invoke(
                    RUN_STEPS_TOOL,
                    click_steps(&args, &window, control, session.clone()),
                )
                .await;
            report["ms"]["click"] = json!(clicking.elapsed().as_millis() as u64);
            let report = clicked(report.clone(), control, result, started);
            // This refusal comes before anything is sent.
            let stalled = report
                .structured_content
                .as_ref()
                .is_some_and(|report| report["code"] == "app_unresponsive");
            if stalled && patient {
                patient = false;
                tokio::time::sleep(REREAD_PAUSE).await;
                continue;
            }
            return Ok(report);
        }
    }
}

impl ActTool {
    fn turn(&self, pid: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        turns.retain(|_, turn| Arc::strong_count(turn) > 1);
        turns.entry(pid).or_default().clone()
    }

    /// The place in `controls` of the one to click, or why there is none and
    /// which ones to show instead.
    async fn pick(
        &self,
        read: &Read,
        controls: &[Control],
        wanted: &str,
        report: &mut Value,
    ) -> Result<usize, (&'static str, Vec<usize>)> {
        let all = || (0..controls.len()).collect::<Vec<_>>();
        if controls.is_empty() {
            return Err((nothing_fits(read, report), all()));
        }
        let candidates: Vec<Candidate> = controls.iter().map(|c| c.candidate.clone()).collect();
        let choice = match self
            .chooser
            .choose(&format!("click {wanted}"), &candidates)
            .await
        {
            Ok(choice) => choice,
            Err(error) => {
                report["error"] = json!(error);
                return Err(("unavailable", all()));
            }
        };
        report["confidence"] = json!(choice.confidence);
        report["agreed"] = json!(choice.agreed);
        report["rounds"] = json!(choice.rounds);
        report["listed"] = json!(controls.len());
        report["ms"]["model"] = json!(choice.model_ms);
        report["ms"]["load"] = json!(choice.load_ms);
        settle(&choice, controls).map_err(|(reason, shown)| match reason {
            "none" => (nothing_fits(read, report), shown),
            other => (other, shown),
        })
    }
}

/// "none" only when the whole window was read. A control missing from a cut
/// short read may well be there.
fn nothing_fits(read: &Read, report: &mut Value) -> &'static str {
    match &read.incomplete {
        Some(why) => {
            report["error"] = json!(why);
            "unread"
        }
        None => "none",
    }
}

/// The controls of a window a click can reach. One without a name of its own
/// takes the first text inside it, as a person reads it, unless a control
/// nearer to that text already has it.
fn controls(read: &Read) -> Vec<Control> {
    let index = |row: &Value, key: &str| row.get(key).and_then(Value::as_u64);
    let clickable = |element: &Value| {
        let role = element.get("role").and_then(Value::as_str);
        role.is_some_and(|role| CLICK_ROLES.contains(&role))
            || element
                .get("actions")
                .and_then(Value::as_array)
                .is_some_and(|actions| {
                    actions
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|action| PRESS_ACTIONS.contains(&action))
                })
    };
    let listed: HashSet<u64> = read
        .elements
        .iter()
        .filter(|element| {
            clickable(element)
                && locate::has_area(element)
                && element.get("enabled").and_then(Value::as_bool) != Some(false)
        })
        .filter_map(|element| index(element, "element_index"))
        .collect();
    let parents: HashMap<u64, u64> = read
        .elements
        .iter()
        .filter_map(|e| Some((index(e, "element_index")?, index(e, "parent_index")?)))
        .collect();
    let mut names: HashMap<u64, String> = read
        .elements
        .iter()
        .filter_map(|e| Some((index(e, "element_index")?, shown_name(e)?)))
        .collect();
    // A row reads as its text; its icon only names it when there is none.
    let (icons, texts): (Vec<&Value>, Vec<&Value>) = read
        .observations
        .iter()
        .chain(read.elements.iter().filter(|element| !clickable(element)))
        .partition(|row| row["role"] == "AXImage");
    for text in texts.into_iter().chain(icons) {
        let Some(name) = shown_name(text) else {
            continue;
        };
        let mut holder = index(text, "parent_index");
        while let Some(at) = holder.filter(|at| !names.contains_key(at)) {
            names.insert(at, name.clone());
            holder = parents.get(&at).copied().filter(|_| !listed.contains(&at));
        }
    }
    read.elements
        .iter()
        .filter_map(|element| {
            let text = |key: &str| element.get(key).and_then(Value::as_str);
            let at = index(element, "element_index").filter(|at| listed.contains(at))?;
            Some(Control {
                candidate: Candidate {
                    role: text("role")?.to_owned(),
                    label: names.get(&at).cloned().or_else(|| id_name(element))?,
                },
                token: text("element_token")?.to_owned(),
                frame: element.get("frame").cloned().unwrap_or(Value::Null),
            })
        })
        .collect()
}

/// The name a person sees on a row, not an id the app gave it. A label can
/// equal the id and still be shown: Calculator's "Add" is both.
fn shown_name(row: &Value) -> Option<String> {
    let text = |key: &str| row.get(key).and_then(Value::as_str);
    let shown = |label: &str| {
        !label.starts_with("_NS:")
            && (text("automation_id") != Some(label)
                || ["title", "description", "value", "placeholder"]
                    .iter()
                    .any(|key| text(key) == Some(label)))
    };
    // Only text shows its value as words; a checkbox's is "1".
    let words = || text("value").filter(|_| text("role") == Some("AXStaticText"));
    locate::label_of(row)
        .filter(|label| shown(label))
        .or_else(words)
        .and_then(as_name)
}

/// The id an app gave a control, for one that shows no name at all.
fn id_name(row: &Value) -> Option<String> {
    locate::label_of(row)
        .filter(|label| !label.starts_with("_NS:"))
        .and_then(as_name)
}

fn as_name(label: &str) -> Option<String> {
    let words: Vec<&str> = label.split_whitespace().collect();
    (!words.is_empty()).then(|| words.join(" ").chars().take(LABEL_CHARS).collect())
}

/// The one control to click, or why there is none and which to show instead.
fn settle(choice: &Choice, controls: &[Control]) -> Result<usize, (&'static str, Vec<usize>)> {
    let all = || (0..controls.len()).collect();
    let Some(index) = choice.index.filter(|index| *index < controls.len()) else {
        return Err(("none", all()));
    };
    if !choice.agreed {
        return Err(("unsure", all()));
    }
    // Told which role is meant, the model still picks the wrong one of two
    // controls with one name in 3 of 80 requests, so the caller chooses.
    let label = |control: &Control| control.candidate.label.to_lowercase();
    let same: Vec<usize> = (0..controls.len())
        .filter(|other| label(&controls[*other]) == label(&controls[index]))
        .collect();
    if same.len() > 1 {
        return Err(("several", same));
    }
    Ok(index)
}

fn click_steps(
    args: &Map<String, Value>,
    window: &Window,
    control: &Control,
    session: Option<String>,
) -> Value {
    let mut step = json!({ "click": {
        "pid": window.pid,
        "window_id": window.window_id,
        "element_token": control.token,
    }});
    if let Some(expect) = args.get("expect") {
        step["expect"] = expect.clone();
    }
    let mut steps = json!({ "steps": [step], "observe": {} });
    if let Some(mode) = args.get("delivery_mode") {
        steps["delivery_mode"] = mode.clone();
    }
    if let Some(session) = session {
        steps["session"] = json!(session);
    }
    steps
}

fn clicked(
    mut report: Value,
    control: &Control,
    result: ToolResult,
    started: Instant,
) -> ToolResult {
    let mut batch = result.structured_content.unwrap_or_default();
    let mut step = batch["steps"][0].take();
    // A failed `expect` comes after the click, any other failure before it.
    let clicked = step["ok"] == true || step["phase"] == "expect";
    report["clicked"] = json!(clicked);
    report["ok"] = json!(result.is_error != Some(true));
    for key in ["message", "code", "phase", "hint", "next_call", "expect"] {
        if !step[key].is_null() {
            report[key] = step[key].take();
        }
    }
    if !batch["observation"].is_null() {
        report["observation"] = batch["observation"].take();
    }
    report["ms"]["total"] = json!(started.elapsed().as_millis() as u64);
    let verb = if clicked { "clicked" } else { "did not click" };
    let mut content = vec![Content::text(format!("act: {verb} {}", control.describe()))];
    content.extend(result.content);
    ToolResult {
        content,
        structured_content: Some(report),
        ..ToolResult {
            is_error: result.is_error,
            ..Default::default()
        }
    }
}

fn hand_back<'c>(
    mut report: Value,
    reason: &'static str,
    controls: impl IntoIterator<Item = &'c Control>,
    wanted: &str,
    started: Instant,
) -> ToolResult {
    let why = match reason {
        "none" => format!("no control here fits \"{wanted}\""),
        "unread" => format!(
            "\"{wanted}\" is not in the part of the window that could be read ({}). Look for it with get_window_state and a `query`, or try again",
            report["error"].as_str().unwrap_or("no reason given")
        ),
        "unsure" => format!("not sure which control \"{wanted}\" is"),
        "several" => format!("several controls are named like \"{wanted}\""),
        _ => format!(
            "the local model did not answer ({})",
            report["error"].as_str().unwrap_or("no reason given")
        ),
    };
    let rows: Vec<String> = controls
        .into_iter()
        .map(|control| {
            let place = &control.frame;
            match (reason, place["x"].as_f64(), place["y"].as_f64()) {
                ("several", Some(x), Some(y)) => {
                    format!("{} {} at {x:.0},{y:.0}", control.token, control.describe())
                }
                _ => format!("{} {}", control.token, control.describe()),
            }
        })
        .collect();
    let shown = &rows[..rows.len().min(DEFAULT_MAX_ELEMENTS)];
    let mut message =
        format!("nothing was clicked: {why}. Click one of `controls` by element_token");
    if shown.len() < rows.len() {
        message += &format!(
            " ({} of {} listed; get_window_state with `query` finds the rest)",
            shown.len(),
            rows.len()
        );
    }
    report["reason"] = json!(reason);
    report["message"] = json!(message);
    report["controls"] = json!(shown);
    if shown.len() < rows.len() {
        report["controls_omitted"] = json!(rows.len() - shown.len());
    }
    report["ms"]["total"] = json!(started.elapsed().as_millis() as u64);
    ToolResult::text(format!("act: {message}:\n{}", shown.join("\n"))).with_structured(report)
}

#[cfg(test)]
mod tests;
