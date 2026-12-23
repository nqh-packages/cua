// SPDX-License-Identifier: MIT

//! `intent`: why the agent makes a call, required on every tool call.
//!
//! The tool list marks it required, and [`missing`] refuses a call to a tool
//! listed that way, so what is advertised and what is enforced cannot differ.
//! Dispatch takes it out of the arguments before any tool sees them. Steps
//! inside `run_steps`, `run_script` and `act` belong to the call that carries
//! them and may leave it out.
//!
//! An intent can hold private words, so it goes only to a log on this machine
//! and never to telemetry.

use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::local_log;

pub const INTENT_ARG: &str = "intent";
const MAX_INTENT_CHARS: usize = 300;

static LOG: OnceLock<PathBuf> = OnceLock::new();

pub fn schema() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "description": "Why you make this call: the result you want for the task, in one short sentence."
    })
}

/// Mark `intent` required in one advertised input schema.
pub fn require(schema: &mut Value) {
    if !schema["properties"].is_object() {
        schema["properties"] = json!({});
    }
    if !schema["properties"][INTENT_ARG].is_object() {
        schema["properties"][INTENT_ARG] = self::schema();
    }
    match schema.get_mut("required").and_then(Value::as_array_mut) {
        Some(required) if required.iter().any(|name| name == INTENT_ARG) => {}
        Some(required) => required.push(json!(INTENT_ARG)),
        None => schema["required"] = json!([INTENT_ARG]),
    }
}

/// The refusal for a call without an `intent` to a tool whose entry in
/// `inventory` (a `tools/list` result) requires one.
pub fn missing(tool: &str, args: &Value, inventory: &Value) -> Option<String> {
    let required = inventory["tools"]
        .as_array()?
        .iter()
        .find(|entry| entry["name"] == tool)?["inputSchema"]["required"]
        .as_array()?
        .iter()
        .any(|name| name == INTENT_ARG);
    let given = args[INTENT_ARG]
        .as_str()
        .is_some_and(|intent| !intent.trim().is_empty());
    (required && !given).then(|| {
        format!(
            "{tool}: missing `intent`, nothing was done. Every tool call must say why it is made. \
             Send the same call again with, for example, \
             \"intent\":\"open the invoice to read its total\""
        )
    })
}

/// Remove the intent from a call's arguments. A tool that declares `intent`
/// in its own schema reads it, so there it stays.
pub fn take(tool_schema: &Value, args: &mut Value) -> Option<String> {
    let intent = if tool_schema["properties"][INTENT_ARG].is_object() {
        args.get(INTENT_ARG)?.clone()
    } else {
        args.as_object_mut()?.remove(INTENT_ARG)?
    };
    let intent = intent.as_str()?.trim();
    (!intent.is_empty()).then(|| intent.chars().take(MAX_INTENT_CHARS).collect())
}

/// Keep every call a result suggests runnable as it is: it serves the same
/// intent.
pub fn carry(intent: &str, value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, field) in fields {
                if key != "next_call" {
                    carry(intent, field);
                    continue;
                }
                for arguments in ["arguments", "args"] {
                    if let Some(Value::Object(arguments)) = field.get_mut(arguments) {
                        arguments.entry(INTENT_ARG).or_insert_with(|| json!(intent));
                    }
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| carry(intent, item)),
        _ => {}
    }
}

/// Log intents to `path`. Set once by the program that owns the runtime.
pub fn log_to(path: PathBuf) {
    let _ = LOG.set(path);
}

/// One finished call. `detail` is its structured result.
pub struct Finished<'a> {
    pub tool: &'a str,
    pub intent: &'a str,
    pub session: Option<&'a str>,
    pub ok: bool,
    pub detail: &'a Value,
    pub ms: u64,
}

/// Add one finished call to the log, if there is one.
pub fn record(call: &Finished<'_>) {
    if let Some(path) = LOG.get() {
        local_log::append(path, &line(call));
    }
}

/// Why a call failed or was refused, wherever its tool puts that: refusals
/// nest it, and a script error without a code still says its kind.
fn code(detail: &Value) -> &Value {
    ["/refusal/code", "/code", "/error/code", "/error/kind"]
        .iter()
        .filter_map(|path| detail.pointer(path))
        .find(|code| code.is_string())
        .unwrap_or(&Value::Null)
}

fn line(call: &Finished<'_>) -> Value {
    json!({
        "at": local_log::unix_seconds(),
        "tool": call.tool,
        "intent": call.intent,
        "session": call.session,
        "ok": call.ok,
        "code": code(call.detail),
        "effect": call.detail["effect"],
        "ms": call.ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inventory() -> Value {
        let mut schema = json!({ "type": "object", "required": ["pid"], "properties": {} });
        require(&mut schema);
        require(&mut schema);
        json!({ "tools": [
            { "name": "click", "inputSchema": schema },
            { "name": "older", "inputSchema": { "type": "object" } },
        ]})
    }

    #[test]
    fn a_logged_failure_names_its_code_wherever_the_tool_puts_it() {
        for (detail, want) in [
            (
                json!({"code": "window_not_found"}),
                json!("window_not_found"),
            ),
            (
                json!({"status": "refused", "refusal": {"code": "stale_element_token"}}),
                json!("stale_element_token"),
            ),
            (
                json!({"error": {"kind": "timeout", "code": null}}),
                json!("timeout"),
            ),
            (
                json!({"error": {"kind": "op_failed", "code": "user_busy"}}),
                json!("user_busy"),
            ),
            (json!({"effect": "confirmed"}), Value::Null),
        ] {
            let logged = line(&Finished {
                tool: "click",
                intent: "save",
                session: None,
                ok: false,
                detail: &detail,
                ms: 1,
            });
            assert_eq!(logged["code"], want, "{detail}");
        }
    }

    #[test]
    fn a_listed_requirement_is_the_enforced_one() {
        let inventory = inventory();
        assert_eq!(
            inventory["tools"][0]["inputSchema"]["required"],
            json!(["pid", "intent"])
        );
        for bad in [json!({}), json!({"intent": " "}), json!({"intent": 1})] {
            let refusal = missing("click", &bad, &inventory).unwrap();
            assert!(refusal.contains("missing `intent`"), "{refusal}");
        }
        assert_eq!(
            missing("click", &json!({"intent": "save"}), &inventory),
            None
        );
        assert_eq!(missing("older", &json!({}), &inventory), None);
        assert_eq!(missing("unknown", &json!({}), &inventory), None);
    }

    #[test]
    fn an_intent_leaves_the_arguments_unless_the_tool_declares_it() {
        let mut args = json!({ "pid": 1, "intent": " save the note " });
        let own = json!({ "properties": { "intent": { "type": "string" } } });
        assert_eq!(take(&own, &mut args).as_deref(), Some("save the note"));
        assert!(args["intent"].is_string());
        assert_eq!(
            take(&json!({}), &mut args).as_deref(),
            Some("save the note")
        );
        assert_eq!(args, json!({ "pid": 1 }));
    }

    #[test]
    fn every_suggested_call_carries_the_intent() {
        let mut value = json!({
            "next_call": { "tool": "click", "arguments": { "pid": 1 } },
            "detail": { "next_call": { "tool": "browser_prepare", "arguments": {} } },
            "steps": [{ "next_call": { "tool": "get_window_state", "args": {} } }],
        });
        carry("save", &mut value);
        assert_eq!(
            value["next_call"]["arguments"],
            json!({ "pid": 1, "intent": "save" })
        );
        assert_eq!(value["detail"]["next_call"]["arguments"]["intent"], "save");
        assert_eq!(value["steps"][0]["next_call"]["args"]["intent"], "save");
    }

    #[test]
    fn a_log_line_says_why_and_how_it_ended() {
        let line = line(&Finished {
            tool: "click",
            intent: "save",
            session: Some("s"),
            ok: false,
            detail: &json!({ "code": "stale" }),
            ms: 7,
        });
        assert_eq!(
            (&line["intent"], &line["session"]),
            (&json!("save"), &json!("s"))
        );
        assert_eq!(
            (&line["ok"], &line["code"]),
            (&json!(false), &json!("stale"))
        );
    }
}
