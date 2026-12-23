// SPDX-License-Identifier: MIT

//! `submit_feedback`: an agent reports what got in its way.
//!
//! The report goes to the shared `agent-feedback` queue on this Mac, through
//! that queue's own command, so its format and owner stay in one place.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use cua_driver_core::{
    protocol::ToolResult,
    tool::{Tool, ToolDef, ToolRegistry},
};

const QUEUE_COMMAND: &str = ".agents/skills/agent-feedback/scripts/agent-feedback";
const QUEUE_NAME: &str = "cua-driver-local";
const TIMEOUT: Duration = Duration::from_secs(20);

pub struct SubmitFeedbackTool {
    command: Option<PathBuf>,
}

static DEF: OnceLock<ToolDef> = OnceLock::new();

#[async_trait]
impl Tool for SubmitFeedbackTool {
    fn def(&self) -> &ToolDef {
        DEF.get_or_init(|| ToolDef {
            name: "submit_feedback".into(),
            description: "Report a problem with this driver to the people who fix it: a wrong or \
                confusing result, a missing option, a call that took several tries. Report each \
                problem once, then carry on with your task. Nothing leaves this Mac."
                .into(),
            input_schema: json!({
                "type": "object",
                "required": ["intent", "kind", "happened"],
                "properties": {
                    "intent": { "type": "string", "minLength": 1, "description": "What you were trying to do when it went wrong." },
                    "kind": { "type": "string", "description": "What sort of problem it is.", "enum": ["friction", "missing-capability", "bug", "confusing-output", "idea"] },
                    "happened": { "type": "string", "minLength": 1, "description": "What went wrong or was missing, with the exact call and error." },
                    "fix": { "type": "string", "description": "The change you propose." }
                },
                "additionalProperties": false
            }),
            read_only: false,
            destructive: false,
            idempotent: false,
            open_world: false,
        })
    }

    async fn invoke(&self, args: Value) -> ToolResult {
        match self.submit(&args).await {
            Ok(receipt) => ToolResult::text(format!(
                "Report {} saved. Carry on with your task.",
                receipt["saved"].as_str().unwrap_or_default()
            ))
            .with_structured(receipt),
            Err((code, message)) => ToolResult::error(format!("submit_feedback: {message}"))
                .with_structured(json!({ "code": code, "message": message })),
        }
    }
}

impl SubmitFeedbackTool {
    async fn submit(&self, args: &Value) -> Result<Value, (&'static str, String)> {
        let text = |key: &str| args[key].as_str().map(str::trim).filter(|v| !v.is_empty());
        let required = |key: &'static str| {
            text(key).ok_or_else(|| ("invalid_arguments", format!("`{key}` is required")))
        };
        let (goal, kind) = (required("intent")?, required("kind")?);
        let happened = required("happened")?;
        let failed = |message: String| ("feedback_unavailable", message);
        let command = self
            .command
            .as_ref()
            .filter(|command| command.exists())
            .ok_or_else(|| failed(format!("~/{QUEUE_COMMAND} is not installed")))?;
        // `--name=value` keeps a value that starts with a dash a value.
        let run = tokio::process::Command::new(command)
            .arg("submit")
            .arg(format!("--tool={QUEUE_NAME}"))
            .arg(format!("--kind={kind}"))
            .arg(format!("--goal={goal}"))
            .arg(format!("--happened={happened}"))
            .arg(format!("--fix={}", text("fix").unwrap_or_default()))
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(TIMEOUT, run)
            .await
            .map_err(|_| failed("the report queue did not answer".into()))?
            .map_err(|error| failed(error.to_string()))?;
        if !output.status.success() {
            let reason = String::from_utf8_lossy(&output.stderr);
            return Err(failed(reason.trim().to_owned()));
        }
        serde_json::from_slice(&output.stdout).map_err(|error| failed(error.to_string()))
    }
}

pub fn register_into(registry: &mut ToolRegistry) {
    let command = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(QUEUE_COMMAND));
    registry.register(Box::new(SubmitFeedbackTool { command }));
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn queue(directory: &std::path::Path, script: &str) -> SubmitFeedbackTool {
        let command = directory.join("queue");
        std::fs::write(&command, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
        SubmitFeedbackTool {
            command: Some(command),
        }
    }

    #[tokio::test]
    async fn a_report_reaches_the_queue_word_for_word() {
        let directory = tempfile::tempdir().unwrap();
        let seen = directory.path().join("seen");
        let tool = queue(
            directory.path(),
            &format!(
                "printf '%s\\n' \"$@\" > '{}'; echo '{{\"saved\":\"r1\"}}'",
                seen.display()
            ),
        );
        let result = tool
            .invoke(json!({"intent": "save $(x)", "kind": "bug", "happened": "--act 'hung'"}))
            .await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert_eq!(result.structured_content.unwrap()["saved"], "r1");
        assert_eq!(
            std::fs::read_to_string(seen).unwrap(),
            "submit\n--tool=cua-driver-local\n--kind=bug\n--goal=save $(x)\n--happened=--act 'hung'\n--fix=\n"
        );
    }

    #[tokio::test]
    async fn a_report_that_was_not_saved_says_so() {
        let directory = tempfile::tempdir().unwrap();
        let args = json!({"intent": "save", "kind": "bug", "happened": "hung"});
        let tool = queue(directory.path(), "echo 'disk full' >&2; exit 1");
        let result = tool.invoke(args.clone()).await;
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.structured_content.unwrap()["message"], "disk full");
        let missing = SubmitFeedbackTool { command: None }.invoke(args).await;
        let code = missing.structured_content.unwrap()["code"].clone();
        assert_eq!(code, "feedback_unavailable");
    }
}
