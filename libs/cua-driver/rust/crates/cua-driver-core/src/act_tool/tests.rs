// SPDX-License-Identifier: MIT

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use async_trait::async_trait;
use serde_json::{json, Value};

use super::ACT_TOOL;
use crate::{
    chooser_client::{Candidate, Choice, Chooser},
    protocol::ToolResult,
    tool::{Tool, ToolDef, ToolRegistry},
};

/// Picks the control whose label is in the task, like the model does.
struct ByLabel {
    agreed: bool,
    seen: Mutex<Vec<(String, Vec<Candidate>)>>,
}

#[async_trait]
impl Chooser for ByLabel {
    async fn choose(&self, task: &str, candidates: &[Candidate]) -> Result<Choice, String> {
        self.seen
            .lock()
            .unwrap()
            .push((task.to_owned(), candidates.to_vec()));
        if task.contains("Broken") {
            return Err("cua-chooser exited".into());
        }
        Ok(Choice {
            index: candidates.iter().position(|c| task.contains(&c.label)),
            confidence: 1.0,
            agreed: self.agreed,
            rounds: 2,
            model_ms: 1,
            load_ms: 0,
        })
    }
}

/// How the fake app answers a read of its window.
#[derive(Clone, Copy, PartialEq)]
enum App {
    Answers,
    CutsShort,
    /// Cuts the first two reads short: the baseline and the one after it.
    WakesUp,
    /// Reads fine, then does not answer the first click.
    Stalls,
    /// Shows a window over its main one that lists nothing.
    CoveredByAShell,
}

struct Fake {
    def: ToolDef,
    app: App,
    reads: Arc<AtomicUsize>,
    clicks: Arc<Mutex<Vec<String>>>,
}

fn row(index: u64, role: &str, label: &str, extra: Value) -> Value {
    let mut row = json!({
        "element_index": index, "depth": 1, "element_token": format!("s1:{index}"), "role": role,
        "label": label, "actions": ["AXPress"], "enabled": true,
        "frame": {"x": index * 10, "y": 5, "w": 8, "h": 8},
    });
    row.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    row
}

#[async_trait]
impl Tool for Fake {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    async fn invoke(&self, args: Value) -> ToolResult {
        match self.def.name.as_str() {
            "list_windows" => {
                let window = |id: u64, z: u64| json!({
                    "pid": 42, "window_id": id, "app_name": "Demo", "title": "Main",
                    "z_index": z, "is_on_screen": true,
                    "bounds": {"x": 0, "y": 0, "width": 800, "height": 600},
                });
                let mut windows = vec![window(7, 1)];
                if self.app == App::CoveredByAShell {
                    windows.push(window(8, 2));
                }
                ToolResult::text("windows").with_structured(json!({ "windows": windows }))
            }
            "get_window_state" if args["window_id"] == 8 => ToolResult::text("tree")
                .with_structured(json!({
                    "pid": 42, "window_id": 8, "elements": [], "degraded": true,
                    "degraded_reason": "ax_window_unresolved: window_id 8 exists",
                })),
            "get_window_state" => ToolResult::text("tree").with_structured(json!({
                "pid": 42, "window_id": 7, "snapshot_id": "s1",
                "truncated": match self.app {
                    App::CutsShort => true,
                    App::WakesUp => self.reads.fetch_add(1, Ordering::SeqCst) < 2,
                    _ => false,
                }, "truncation_reason": "app_unresponsive",
                "tree_markdown": "- [1] AXButton \"Save\"\n",
                "elements": [
                    row(1, "AXButton", "Save", json!({})),
                    row(2, "AXButton", "Send", json!({"enabled": false})),
                    row(3, "AXButton", "Hidden", json!({"frame": {"x": 0, "y": 0, "w": 0, "h": 0}})),
                    row(4, "AXStaticText", "Notes", json!({"actions": ["AXShowMenu"]})),
                    row(5, "AXRow", "", json!({"actions": []})),
                    row(6, "AXStaticText", "Groceries", json!({"actions": [], "parent_index": 5})),
                    row(7, "AXButton", "Settle", json!({})),
                    row(8, "AXButton", "Settle", json!({})),
                    row(9, "AXButton", "_NS:12", json!({})),
                    row(10, "AXRow", "", json!({"actions": []})),
                    row(11, "AXCell", "", json!({"actions": [], "parent_index": 10})),
                    row(12, "AXRow", "", json!({"actions": []})),
                    row(13, "AXCheckBox", "Done", json!({"parent_index": 12, "automation_id": "Done"})),
                    row(14, "AXTextField", "Search", json!({})),
                    row(15, "AXButton", "search", json!({"parent_index": 14})),
                ],
                "observations": [
                    {"role": "AXImage", "depth": 3, "parent_index": 11, "label": "warning"},
                    {"role": "AXStaticText", "depth": 3, "parent_index": 11, "label": "title-id",
                     "automation_id": "title-id", "value": "Invoice"},
                    {"role": "AXStaticText", "depth": 3, "parent_index": 11, "label": "Yesterday"},
                ],
            })),
            "click" => {
                let token = args["element_token"].as_str().unwrap_or_default().to_owned();
                let mut clicks = self.clicks.lock().unwrap();
                clicks.push(token);
                if self.app == App::Stalls && clicks.len() == 1 {
                    return ToolResult::error("pid 42 is not answering")
                        .with_structured(json!({ "code": "app_unresponsive" }));
                }
                ToolResult::text("clicked")
            }
            other => ToolResult::text(other.to_owned()),
        }
    }
}

struct Harness {
    registry: Arc<ToolRegistry>,
    chooser: Arc<ByLabel>,
    clicks: Arc<Mutex<Vec<String>>>,
    log: tempfile::TempPath,
}

impl Harness {
    fn new(agreed: bool) -> Self {
        Self::reading(agreed, App::Answers)
    }

    fn reading(agreed: bool, app: App) -> Self {
        let clicks = Arc::<Mutex<Vec<String>>>::default();
        let chooser = Arc::new(ByLabel {
            agreed,
            seen: Mutex::default(),
        });
        let reads = Arc::<AtomicUsize>::default();
        let mut registry = ToolRegistry::new();
        for name in ["click", "get_window_state", "list_windows", "list_apps"] {
            registry.register(Box::new(Fake {
                def: ToolDef {
                    name: name.into(),
                    description: "fake".into(),
                    input_schema: json!({ "type": "object", "properties": {
                        "pid": {"type": "integer"}, "window_id": {"type": "integer"},
                        "element_token": {"type": "string"}
                    }}),
                    read_only: name != "click",
                    destructive: false,
                    idempotent: false,
                    open_world: false,
                },
                app,
                reads: reads.clone(),
                clicks: clicks.clone(),
            }));
        }
        registry.register_session_tools();
        let log = tempfile::NamedTempFile::new().unwrap().into_temp_path();
        registry.register_act_tool(chooser.clone(), Some(log.to_path_buf()));
        let registry = Arc::new(registry);
        registry.init_self_weak();
        Self {
            registry,
            chooser,
            clicks,
            log,
        }
    }

    async fn act(&self, click: &str) -> Value {
        let result = self
            .registry
            .invoke(ACT_TOOL, json!({ "click": click, "app": "Demo" }))
            .await;
        result
            .structured_content
            .unwrap_or_else(|| panic!("{:?}", result.content))
    }

    fn clicks(&self) -> Vec<String> {
        self.clicks.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn clicks_the_named_control_and_reports_the_change() {
    let harness = Harness::new(true);
    let report = harness.act("the Save button").await;
    assert_eq!(report["clicked"], true, "{report}");
    assert_eq!(report["control"], "AXButton \"Save\"");
    assert_eq!(report["observation"]["ok"], true, "{report}");
    assert_eq!(harness.clicks(), ["s1:1"]);
    assert_eq!(
        harness.chooser.seen.lock().unwrap()[0].0,
        "click the Save button"
    );
}

#[tokio::test]
async fn a_row_is_known_by_the_text_inside_it() {
    let harness = Harness::new(true);
    let report = harness.act("Groceries").await;
    assert_eq!(report["control"], "AXRow \"Groceries\"", "{report}");
    assert_eq!(harness.clicks(), ["s1:5"]);
}

#[tokio::test]
async fn the_model_sees_only_named_controls_a_click_can_reach() {
    let harness = Harness::new(true);
    harness.act("Save").await;
    let seen = harness.chooser.seen.lock().unwrap();
    let labels: Vec<&str> = seen[0].1.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "Save",
            "Groceries",
            "Settle",
            "Settle",
            "Invoice",
            "Done",
            "Search",
            "search"
        ]
    );
}

#[test]
fn a_label_that_is_only_an_id_is_not_a_name() {
    let name = |row: Value| super::shown_name(&row);
    let id = json!({"label": "Add", "automation_id": "Add"});
    assert_eq!(name(id), None);
    let shown = json!({"label": "Add", "automation_id": "Add", "description": "Add"});
    assert_eq!(name(shown).as_deref(), Some("Add"));
    let valued = |role: &str| {
        name(json!({"role": role, "label": "result", "automation_id": "result", "value": "1"}))
    };
    assert_eq!(valued("AXStaticText").as_deref(), Some("1"));
    assert_eq!(valued("AXCheckBox"), None);
}

#[tokio::test]
async fn text_no_click_can_reach_names_the_nearest_control_around_it() {
    let harness = Harness::new(true);
    let report = harness.act("Invoice").await;
    assert_eq!(report["control"], "AXCell \"Invoice\"", "{report}");
    assert_eq!(harness.clicks(), ["s1:11"]);
}

#[tokio::test]
async fn a_name_shared_across_roles_is_handed_back() {
    let harness = Harness::new(true);
    for click in ["Search", "the Search field"] {
        let report = harness.act(click).await;
        assert_eq!(report["reason"], "several", "{report}");
        assert_eq!(report["controls"].as_array().unwrap().len(), 2);
    }
    assert!(harness.clicks().is_empty());
}

#[tokio::test]
async fn hands_back_the_controls_instead_of_guessing() {
    for (agreed, click, reason, controls) in [
        (true, "Print", "none", 8),
        (false, "Save", "unsure", 8),
        (true, "Settle", "several", 2),
        (true, "Broken", "unavailable", 8),
    ] {
        let harness = Harness::new(agreed);
        let report = harness.act(click).await;
        assert_eq!(report["clicked"], false, "{report}");
        assert_eq!(report["reason"], reason, "{report}");
        assert_eq!(
            report["controls"].as_array().unwrap().len(),
            controls,
            "{report}"
        );
        assert!(harness.clicks().is_empty(), "{click} must not click");
    }
}

#[tokio::test]
async fn a_control_missing_from_a_cut_short_read_is_not_called_absent() {
    let harness = Harness::reading(true, App::CutsShort);
    let report = harness.act("Print").await;
    assert_eq!(report["reason"], "unread", "{report}");
    assert_eq!(report["error"], "app_unresponsive");
    assert_eq!(harness.act("Save").await["clicked"], true);
}

#[tokio::test]
async fn an_app_that_answers_its_first_read_in_part_is_read_again() {
    let report = Harness::reading(true, App::WakesUp).act("Print").await;
    assert_eq!(report["reason"], "none", "{report}");
    assert!(report["error"].is_null(), "{report}");
}

#[tokio::test]
async fn an_app_that_stalls_before_the_click_is_tried_once_more() {
    let harness = Harness::reading(true, App::Stalls);
    let report = harness.act("Save").await;
    assert_eq!(report["clicked"], true, "{report}");
    assert!(report["code"].is_null(), "{report}");
    assert_eq!(harness.clicks.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_surface_that_lists_nothing_does_not_hide_the_window_below_it() {
    let report = Harness::reading(true, App::CoveredByAShell)
        .act("Save")
        .await;
    assert_eq!(report["clicked"], true, "{report}");
    assert_eq!(report["window"]["window_id"], 7);
}

/// A browser builds its page for accessibility late: until then a window reads
/// as toolbar only, with nothing cut short.
#[test]
fn a_page_that_is_not_built_yet_makes_the_read_incomplete() {
    let why = |state: Value| crate::batch_tools::locate::incomplete(&state);
    assert_eq!(why(json!({"elements_complete": false})), None);
    let pending = why(json!({"web_content_pending": "a long note"})).unwrap();
    assert!(pending.contains("page"), "{pending}");
    assert_eq!(
        why(json!({"truncated": true, "truncation_reason": "timeout"})).as_deref(),
        Some("timeout")
    );
}

#[tokio::test]
async fn a_failed_check_still_says_the_click_happened() {
    let harness = Harness::new(true);
    let result = harness
        .registry
        .invoke(
            ACT_TOOL,
            json!({
                "click": "Save", "app": "Demo",
                "expect": [{ "name": "Saved", "timeout_ms": 0 }],
            }),
        )
        .await;
    let report = result.structured_content.unwrap();
    assert_eq!(
        (result.is_error, &report["clicked"]),
        (Some(true), &json!(true)),
        "{report}"
    );
    assert_eq!(harness.clicks(), ["s1:1"]);
}

#[tokio::test]
async fn every_request_is_logged_with_what_was_asked_and_picked() {
    let harness = Harness::new(true);
    harness.act("Save").await;
    harness.act("Print").await;
    let log = std::fs::read_to_string(&harness.log).unwrap();
    let lines: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(
        (
            &lines[0]["wanted"],
            &lines[0]["control"],
            &lines[0]["clicked"]
        ),
        (&json!("Save"), &json!("AXButton \"Save\""), &json!(true))
    );
    assert_eq!(lines[1]["reason"], "none");
    assert!(lines[1].get("controls").is_none());
}
