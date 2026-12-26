/* -------------------------------------------------------------------------- */
/*                                 lenient.rs                                 */
/* -------------------------------------------------------------------------- */

//! Arguments of the built-in tools as other agents spell them. The tools
//! refuse any argument they do not know, and models trained on Claude Code's
//! or opencode's tools often send `file_path`, `old_string` or a timeout in
//! milliseconds. Those are mapped to hey's own before the call, so the model
//! is not made to retry over a spelling. The tools' schemas stay as they are.

use rig_agent::agent::{AgentHook, DispatchAction, DispatchEvent, HookContext};
use serde_json::{Map, Value, json};

/// Canonicalize model calls before policy hooks see them.
pub struct CanonicalArgs;

impl AgentHook for CanonicalArgs {
    async fn on_dispatch(&self, _ctx: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        let (Some(tool), Some(args)) = (event.tool_name(), event.tool_args()) else {
            return DispatchAction::proceed();
        };
        let Ok(value) = serde_json::from_str::<Value>(args) else {
            return DispatchAction::proceed();
        };
        let normalized = normalize_dispatch(tool, value.clone());
        if normalized == value {
            DispatchAction::proceed()
        } else {
            DispatchAction::rewrite_tool_args(event.kind, normalized)
        }
    }
}

/// The dispatch wrapper consumes the background flag before the typed shell tool.
pub fn normalize_dispatch(tool: &str, args: Value) -> Value {
    let background =
        matches!(tool, "shell" | "bash") && args["run_in_background"].as_bool() == Some(true);
    let mut args = normalize(tool, args);
    if background {
        args["run_in_background"] = Value::Bool(true);
    }
    args
}

/// `args` for tool `name`, with other agents' spellings turned into hey's.
pub fn normalize(name: &str, mut args: Value) -> Value {
    let Some(object) = args.as_object_mut() else {
        return args;
    };
    match name {
        "read" | "read_pdf" | "write" | "list" | "delete" => path(object),
        "read_many" => {
            if let Some(files) = object.get_mut("files").and_then(Value::as_array_mut) {
                for file in files.iter_mut().filter_map(Value::as_object_mut) {
                    path(file);
                }
            }
        }
        "move" => relocate(object),
        "move_many" => {
            if let Some(moves) = object.get_mut("moves").and_then(Value::as_array_mut) {
                for pair in moves.iter_mut().filter_map(Value::as_object_mut) {
                    relocate(pair);
                }
            }
        }
        "fetch" => {
            // Claude Code's WebFetch takes a prompt to run over the page.
            object.remove("prompt");
        }
        "web_search" => {
            for key in ["allowed_domains", "blocked_domains"] {
                object.remove(key);
            }
        }
        "spawn_process" => {
            shell(object);
            // It has no timeout: the process runs until it ends or is killed.
            object.remove("timeout_secs");
        }
        "edit" => edit(object),
        "edit_many" => {
            // The list sent as a JSON string.
            if let Some(Value::String(text)) = object.get("files")
                && let Ok(parsed @ Value::Array(_)) = serde_json::from_str::<Value>(text)
            {
                object.insert("files".into(), parsed);
            }
            if let Some(files) = object.get_mut("files").and_then(Value::as_array_mut) {
                files
                    .iter_mut()
                    .filter_map(Value::as_object_mut)
                    .for_each(edit);
            }
        }
        "shell" | "bash" => shell(object),
        "search" => search(object),
        _ => {}
    }
    args
}

/// The optional arguments of a tool taking `parameters` that are strings.
pub fn optional_strings(parameters: &Value) -> Vec<String> {
    let required = parameters["required"].as_array();
    parameters["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, schema)| {
            schema["type"] == "string"
                && !required.is_some_and(|required| required.iter().any(|of| of == name.as_str()))
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Parts of the names of arguments in which a lone space can be meant.
const SPACED: &[&str] = &[
    "text", "content", "sep", "delim", "join", "pad", "fill", "indent", "prefix", "suffix", "char",
    "pattern", "query", "replace", "quote",
];

/// Whether `value`, given for the optional string `name`, says nothing.
fn blank(name: &str, value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let name = name.to_lowercase();
    text.is_empty()
        || text.chars().all(|c| c == ' ') && !SPACED.iter().any(|part| name.contains(part))
}

/// `args` without the `optional` ones that are blank: models that fill in
/// every field send `""` or `" "` for one they mean to leave out. Required
/// arguments, such as the content of an empty file, stay, as do spaces where
/// they may be meant, such as in a separator.
pub fn without_blanks(mut args: Value, optional: &[String]) -> Value {
    if let Some(object) = args.as_object_mut() {
        object.retain(|name, value| !optional.contains(name) || !blank(name, value));
    }
    args
}

/// Renames `from` to `to` unless `to` is already given.
fn rename(object: &mut Map<String, Value>, from: &[&str], to: &str) {
    for from in from {
        if let Some(value) = object.remove(*from) {
            object.entry(to).or_insert(value);
        }
    }
}

fn path(object: &mut Map<String, Value>) {
    rename(
        object,
        &[
            "file_path",
            "filePath",
            "filepath",
            "file",
            "filename",
            "file_name",
        ],
        "path",
    );
    rename(object, &["directory", "dir"], "path");
}

fn relocate(object: &mut Map<String, Value>) {
    rename(
        object,
        &[
            "source",
            "src",
            "old_path",
            "oldPath",
            "from_path",
            "source_path",
        ],
        "from",
    );
    rename(
        object,
        &[
            "destination",
            "dest",
            "new_path",
            "newPath",
            "to_path",
            "destination_path",
        ],
        "to",
    );
}

fn edit(object: &mut Map<String, Value>) {
    path(object);
    replacement(object);
    // The list sent as a JSON string, or as one edit rather than a list.
    if let Some(Value::String(text)) = object.get("edits")
        && let Ok(parsed @ (Value::Array(_) | Value::Object(_))) =
            serde_json::from_str::<Value>(text)
    {
        object.insert("edits".into(), parsed);
    }
    if let Some(Value::Object(_)) = object.get("edits") {
        let single = object.remove("edits").unwrap_or_default();
        object.insert("edits".into(), Value::Array(vec![single]));
    }
    // One flat replacement, as other agents' edit tools take it.
    if !object.contains_key("edits") && object.contains_key("old_text") {
        let mut flat = Map::new();
        for key in ["old_text", "new_text", "replace_all"] {
            if let Some(value) = object.remove(key) {
                flat.insert(key.into(), value);
            }
        }
        object.insert("edits".into(), json!([flat]));
    }
    if let Some(Value::Array(edits)) = object.get_mut("edits") {
        for edit in edits.iter_mut().filter_map(Value::as_object_mut) {
            replacement(edit);
        }
    }
}

fn replacement(object: &mut Map<String, Value>) {
    rename(
        object,
        &["old_string", "oldString", "old_str", "oldText", "old"],
        "old_text",
    );
    rename(
        object,
        &["new_string", "newString", "new_str", "newText", "new"],
        "new_text",
    );
    rename(
        object,
        &["replaceAll", "replace_all_occurrences"],
        "replace_all",
    );
}

fn shell(object: &mut Map<String, Value>) {
    rename(
        object,
        &[
            "workdir",
            "working_dir",
            "working_directory",
            "directory",
            "dir",
        ],
        "cwd",
    );
    // Other agents give the timeout in milliseconds.
    for key in ["timeout", "timeout_ms", "timeoutMs"] {
        if let Some(value) = object.remove(key) {
            let secs = match value.as_f64() {
                Some(millis) if millis > 0.0 => Some((millis / 1000.0).ceil() as u64),
                _ => None,
            };
            if let Some(secs) = secs {
                object.entry("timeout_secs").or_insert(json!(secs));
            }
        }
    }
    // Only there to tell the user what the command is for.
    object.remove("description");
    object.remove("run_in_background");
}

fn search(object: &mut Map<String, Value>) {
    path(object);
    rename(object, &["include"], "glob");
    rename(object, &["query", "regex"], "pattern");
    let literal = object
        .remove("literal")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let sensitive = object
        .remove("caseSensitive")
        .and_then(|value| value.as_bool());
    let insensitive = ["-i", "case_insensitive", "ignore_case"]
        .into_iter()
        .any(|key| {
            object
                .remove(key)
                .and_then(|value| value.as_bool())
                .unwrap_or(false)
        })
        || sensitive == Some(false);
    if let Some(Value::String(pattern)) = object.get_mut("pattern") {
        if literal {
            *pattern = regex::escape(pattern);
        }
        if insensitive && !pattern.starts_with("(?i)") {
            pattern.insert_str(0, "(?i)");
        }
    }
    if object
        .remove("output_mode")
        .is_some_and(|mode| mode == "files_with_matches")
    {
        object.entry("files").or_insert(json!(true));
    }
    // Limits and context the tool has no counterpart for.
    for key in [
        "limit",
        "head_limit",
        "offset",
        "context",
        "-A",
        "-B",
        "-C",
        "-n",
        "multiline",
        "type",
    ] {
        object.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_code_edit_becomes_a_one_replacement_edit() {
        let args =
            json!({"file_path": "a.rs", "old_string": "x", "new_string": "y", "replace_all": true});
        assert_eq!(
            normalize("edit", args),
            json!({"path": "a.rs", "edits": [{"old_text": "x", "new_text": "y", "replace_all": true}]})
        );
    }

    #[test]
    fn opencode_edit_and_edits_in_a_list_are_renamed() {
        let flat = json!({"filePath": "a", "oldString": "x", "newString": "y", "replaceAll": true});
        assert_eq!(
            normalize("edit", flat),
            json!({"path": "a", "edits": [{"old_text": "x", "new_text": "y", "replace_all": true}]})
        );
        let listed = json!({"path": "a", "edits": [{"old_string": "x", "new_string": "y"}]});
        assert_eq!(
            normalize("edit", listed),
            json!({"path": "a", "edits": [{"old_text": "x", "new_text": "y"}]})
        );
    }

    #[test]
    fn hey_own_arguments_are_left_alone() {
        let args = json!({"path": "a", "edits": [{"old_text": "x", "new_text": "y"}]});
        assert_eq!(normalize("edit", args.clone()), args);
        let read = json!({"path": "a", "offset": 3, "limit": 5});
        assert_eq!(normalize("read", read.clone()), read);
    }

    #[test]
    fn a_path_given_twice_keeps_heys() {
        let args = json!({"path": "a", "file_path": "b"});
        assert_eq!(normalize("read", args), json!({"path": "a"}));
    }

    #[test]
    fn dispatch_preserves_the_shell_background_flag_until_the_wrapper() {
        let args = json!({"command":"true","workdir":"/tmp","run_in_background":true});
        let dispatch = normalize_dispatch("shell", args);
        assert_eq!(dispatch["cwd"], "/tmp");
        assert_eq!(dispatch["run_in_background"], true);
        assert!(
            normalize("spawn_process", dispatch)
                .get("run_in_background")
                .is_none()
        );
    }

    #[test]
    fn shell_timeout_in_milliseconds_becomes_seconds() {
        let args =
            json!({"command": "ls", "timeout": 120000, "workdir": "/tmp", "description": "list"});
        assert_eq!(
            normalize("shell", args),
            json!({"command": "ls", "timeout_secs": 120, "cwd": "/tmp"})
        );
        let short = json!({"command": "ls", "timeout": 1500});
        assert_eq!(
            normalize("shell", short),
            json!({"command": "ls", "timeout_secs": 2})
        );
    }

    #[test]
    fn search_options_of_other_agents_become_patterns_and_globs() {
        let args = json!({"pattern": "a.b", "include": "*.rs", "literal": true, "caseSensitive": false, "limit": 10});
        assert_eq!(
            normalize("search", args),
            json!({"pattern": "(?i)a\\.b", "glob": "*.rs"})
        );
        let claude = json!({"pattern": "foo", "-i": true, "output_mode": "files_with_matches", "head_limit": 5});
        assert_eq!(
            normalize("search", claude),
            json!({"pattern": "(?i)foo", "files": true})
        );
    }

    #[test]
    fn move_delete_fetch_and_web_search_spellings_are_mapped() {
        assert_eq!(
            normalize("move", json!({"source": "a", "destination": "b"})),
            json!({"from": "a", "to": "b"})
        );
        assert_eq!(
            normalize("delete", json!({"file_path": "a"})),
            json!({"path": "a"})
        );
        assert_eq!(
            normalize("fetch", json!({"url": "u", "prompt": "summarise"})),
            json!({"url": "u"})
        );
        assert_eq!(
            normalize(
                "web_search",
                json!({"query": "q", "allowed_domains": ["a.com"]})
            ),
            json!({"query": "q"})
        );
    }

    #[test]
    fn edits_sent_as_a_json_string_or_a_single_object_become_a_list() {
        let text =
            json!({"path": "a", "edits": "[{\"old_string\": \"x\", \"new_string\": \"y\"}]"});
        let expected = json!({"path": "a", "edits": [{"old_text": "x", "new_text": "y"}]});
        assert_eq!(normalize("edit", text), expected);
        let batch = json!({"files": [{"file_path": "a", "old_string": "x", "new_string": "y"}]});
        let text = json!({"files": batch["files"].to_string()});
        for args in [batch, text] {
            assert_eq!(normalize("edit_many", args), json!({"files": [expected]}));
        }
        let single = json!({"path": "a", "edits": {"old_text": "x", "new_text": "y"}});
        assert_eq!(normalize("edit", single), expected);
        let broken = json!({"path": "a", "edits": "[{\"old_text\">"});
        assert_eq!(normalize("edit", broken.clone()), broken);
    }

    #[test]
    fn only_blank_optional_strings_are_left_out() {
        let schema = json!({"type": "object", "required": ["content"], "properties": {
            "content": {"type": "string"}, "mode": {"type": "string"},
            "cwd": {"type": "string"}, "limit": {"type": "integer"}}});
        let optional = optional_strings(&schema);
        assert_eq!(
            without_blanks(
                json!({"content": "", "mode": "", "cwd": "a", "limit": 0}),
                &optional
            ),
            json!({"content": "", "cwd": "a", "limit": 0})
        );
        assert_eq!(without_blanks(json!("x"), &optional), json!("x"));
        assert_eq!(
            without_blanks(json!({"content": " ", "mode": " ", "cwd": "  "}), &optional),
            json!({"content": " "})
        );
        let meant = ["separator".to_owned(), "text".to_owned(), "eol".to_owned()];
        let args = json!({"separator": " ", "text": "  ", "eol": "\n"});
        assert_eq!(without_blanks(args.clone(), &meant), args);
    }

    #[test]
    fn other_tools_and_non_objects_pass_through() {
        let args = json!({"file_path": "a"});
        assert_eq!(normalize("table", args.clone()), args);
        assert_eq!(normalize("read", json!("x")), json!("x"));
    }
}
