//! `restate_task`: the model states the contract for a non-trivial task before
//! working. Execution pauses like `ask_the_user`; the controller (human or
//! agentmode) confirms or corrects it. A confirmed contract is pinned in the
//! system prompt (see `system_prompt::with_contract_section`), so it survives
//! trimming and compaction and is re-read on every request.
use super::icons;
use crate::tools::{FunctionDefinition, Tool};
use serde_json::{Value, json};

pub fn get_definition() -> Tool {
    let text = |d: &str| json!({"type": "string", "description": d});
    Tool {
        tool_type: "function".to_string(),
        function: FunctionDefinition {
            name: "restate_task".to_string(),
            description: "Before any non-trivial task (more than one small edit, ambiguous wording, or a request that names an existing project), restate the task in your own words and wait for the user to confirm or correct it. Do no other work until it is confirmed. Re-call it if the scope changes.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "deliverable": text("What will exist or change when done, concretely (files, behaviour). Say whether you are modifying existing code or creating something new, and why."),
                    "in_scope": text("What is included"),
                    "out_of_scope": text("What is explicitly excluded, including anything the user prohibited"),
                    "acceptance_criteria": {"type": "array", "items": {"type": "string"}, "description": "Numbered, checkable criteria"},
                    "verification": text("The exact commands or checks you will run to prove each criterion"),
                    "description": text("Short description of the action"),
                    "tool_call_id": text("A unique, descriptive identifier for this call")
                },
                "required": ["deliverable", "in_scope", "out_of_scope", "acceptance_criteria", "verification", "description", "tool_call_id"]
            }),
        },
    }
}

/// The restatement as shown to the controller and pinned after confirmation.
pub fn format(args: &Value) -> String {
    let s = |k: &str| args[k].as_str().unwrap_or("").trim().to_string();
    let criteria = args["acceptance_criteria"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .enumerate()
                .map(|(i, c)| format!("  {}. {}", i + 1, c.as_str().unwrap_or("").trim()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    format!(
        "Deliverable: {}\nIn scope: {}\nOut of scope: {}\nAcceptance criteria:\n{}\nVerification: {}",
        s("deliverable"),
        s("in_scope"),
        s("out_of_scope"),
        criteria,
        s("verification")
    )
}

pub fn get_ui_description(arguments: &Value) -> String {
    format!(
        "{} Task restatement awaiting confirmation:\n{}",
        icons::WARNING,
        format(arguments)
    )
}

/// True when a controller reply confirms the restatement.
pub fn is_confirmation(answer: &str) -> bool {
    let first = answer
        .trim()
        .split(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        first.as_str(),
        "confirm" | "confirmed" | "yes" | "approved" | "approve" | "ok" | "okay" | "lgtm"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confirmation_detection() {
        assert!(is_confirmation("Confirmed."));
        assert!(is_confirmation("  yes, go"));
        assert!(!is_confirmation("No: you should modify the existing app"));
        assert!(!is_confirmation("not confirmed"));
    }
    #[test]
    fn formats_numbered_criteria() {
        let t = format(
            &json!({"deliverable":"d","in_scope":"i","out_of_scope":"o","acceptance_criteria":["a","b"],"verification":"v"}),
        );
        assert!(t.contains("1. a") && t.contains("2. b"));
    }
}
