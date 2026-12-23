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

use std::collections::HashMap;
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

pub struct ActTool {
    registry: RegistrySlot,
    chooser: Arc<dyn Chooser>,
    log: Option<PathBuf>,
}

impl ActTool {
    pub fn new(registry: RegistrySlot, chooser: Arc<dyn Chooser>, log: Option<PathBuf>) -> Self {
        Self {
            registry,
            chooser,
            log,
        }
    }

    fn record(&self, wanted: &Value, result: &ToolResult) {
        let (Some(path), Some(report)) = (&self.log, &result.structured_content) else {
            return;
        };
        let mut line = json!({
            "at": unix_seconds(),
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
        if let Err(error) = append_private(path, &line) {
            tracing::warn!("act: could not write {}: {error}", path.display());
        }
    }
}

static DEF: OnceLock<ToolDef> = OnceLock::new();

#[async_trait]
impl Tool for ActTool {
    fn def(&self) -> &ToolDef {
        DEF.get_or_init(|| ToolDef {
            name: ACT_TOOL.into(),
            description: "Click one control you name in words, without reading the window first: a local \
                model reads it, picks the control, clicks it and returns what changed (about 1 s). \
                Name the control as it is shown (\"Save\", \"the Reply button\", \"the search field\"), \
                not the goal (\"empty the trash\").\n\
                \n\
                `clicked:true` names the `control` it clicked; check that it is the one you meant. \
                `clicked:false` means nothing was clicked: `reason` is none, unsure, several or \
                unavailable, and `controls` lists what is there, so click by element_token next. \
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

fn append_private(path: &std::path::Path, line: &Value) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)?
        .write_all(format!("{line}\n").as_bytes())
}

fn unix_seconds() -> u64 {
    std::time::SystemTime::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| elapsed.as_secs())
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
        let window = locator.window(&spec).await.map_err(miss)?;
        let read = locator.read(&window).await.map_err(miss)?;
        let controls = controls(&read);
        let mut report = json!({
            "clicked": false,
            "window": window.to_json(),
            "ms": { "read": started.elapsed().as_millis() as u64 },
        });
        if controls.is_empty() {
            return Ok(hand_back(report, "none", &controls, &wanted, started));
        }

        let candidates: Vec<Candidate> = controls.iter().map(|c| c.candidate.clone()).collect();
        let task = format!("click {wanted}");
        let choice = match self.chooser.choose(&task, &candidates).await {
            Ok(choice) => choice,
            Err(error) => {
                report["error"] = json!(error);
                return Ok(hand_back(
                    report,
                    "unavailable",
                    &controls,
                    &wanted,
                    started,
                ));
            }
        };
        report["confidence"] = json!(choice.confidence);
        report["agreed"] = json!(choice.agreed);
        report["rounds"] = json!(choice.rounds);
        report["listed"] = json!(controls.len());
        report["ms"]["model"] = json!(choice.model_ms);
        report["ms"]["load"] = json!(choice.load_ms);
        let control = match settle(&choice, &controls) {
            Ok(control) => control,
            Err((reason, shown)) => {
                return Ok(hand_back(report, reason, shown, &wanted, started));
            }
        };
        report["control"] = json!(control.describe());

        let clicking = Instant::now();
        let result = registry
            .invoke(
                RUN_STEPS_TOOL,
                click_steps(&args, &window, control, session),
            )
            .await;
        report["ms"]["click"] = json!(clicking.elapsed().as_millis() as u64);
        Ok(clicked(report, control, result, started))
    }
}

/// The controls of a window a click can reach. A row or cell without a name
/// of its own takes the first name inside it, as a person reads it.
fn controls(read: &Read) -> Vec<Control> {
    let own_name = |element: &Value| {
        locate::label_of(element)
            // An AppKit nib id, not a name anyone sees.
            .filter(|label| !label.starts_with("_NS:"))
            .map(|label| {
                let words: Vec<&str> = label.split_whitespace().collect();
                words
                    .join(" ")
                    .chars()
                    .take(LABEL_CHARS)
                    .collect::<String>()
            })
    };
    let index = |element: &Value, key: &str| element.get(key).and_then(Value::as_u64);
    let parents: HashMap<u64, u64> = read
        .elements
        .iter()
        .filter_map(|e| Some((index(e, "element_index")?, index(e, "parent_index")?)))
        .collect();
    let mut names: HashMap<u64, String> = read
        .elements
        .iter()
        .filter_map(|e| Some((index(e, "element_index")?, own_name(e)?)))
        .collect();
    for element in &read.elements {
        let (Some(mut at), Some(name)) = (index(element, "element_index"), own_name(element))
        else {
            continue;
        };
        while let Some(&parent) = parents.get(&at) {
            if names.contains_key(&parent) {
                break;
            }
            names.insert(parent, name.clone());
            at = parent;
        }
    }
    read.elements
        .iter()
        .filter_map(|element| {
            let text = |key: &str| element.get(key).and_then(Value::as_str);
            let role = text("role")?;
            let presses = element
                .get("actions")
                .and_then(Value::as_array)
                .is_some_and(|actions| {
                    actions
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|action| PRESS_ACTIONS.contains(&action))
                });
            let enabled = element.get("enabled").and_then(Value::as_bool) != Some(false);
            if !enabled || !locate::has_area(element) || !(presses || CLICK_ROLES.contains(&role)) {
                return None;
            }
            Some(Control {
                candidate: Candidate {
                    role: role.to_owned(),
                    label: names.get(&index(element, "element_index")?)?.clone(),
                },
                token: text("element_token")?.to_owned(),
                frame: element.get("frame").cloned().unwrap_or(Value::Null),
            })
        })
        .collect()
}

/// The one control to click, or why there is none and which to show instead.
fn settle<'c>(
    choice: &Choice,
    controls: &'c [Control],
) -> Result<&'c Control, (&'static str, Vec<&'c Control>)> {
    let all = || controls.iter().collect();
    let Some(control) = choice.index.and_then(|index| controls.get(index)) else {
        return Err(("none", all()));
    };
    if !choice.agreed {
        return Err(("unsure", all()));
    }
    // The model sees role and name only, so it cannot tell these apart.
    let same: Vec<&Control> = controls
        .iter()
        .filter(|other| other.candidate == control.candidate)
        .collect();
    if same.len() > 1 {
        return Err(("several", same));
    }
    Ok(control)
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
        "unsure" => format!("not sure which control \"{wanted}\" is"),
        "several" => format!("several controls are named like \"{wanted}\""),
        _ => "the local model did not answer".to_owned(),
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
    let message = format!("nothing was clicked: {why}. Click one of `controls` by element_token");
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
