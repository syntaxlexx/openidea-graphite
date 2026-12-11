//! Stack graph read from `gt state` and pull-request hints from `gt log`.

use serde_json::Value;

/// One tracked branch in the Graphite metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub parent: Option<String>,
    pub trunk: bool,
    pub needs_restack: bool,
    pub frozen: bool,
    pub pr: Option<u32>,
}

/// Branches in the order `gt state` printed them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StackState {
    pub branches: Vec<Branch>,
}

impl StackState {
    pub fn get(&self, name: &str) -> Option<&Branch> {
        self.branches.iter().find(|b| b.name == name)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Parent before children, trunks first, so a tree widget can link each row.
    pub fn rows(&self) -> Vec<StackRow> {
        let mut seen = Vec::new();
        let mut out = Vec::new();
        let roots: Vec<&str> = self
            .branches
            .iter()
            .filter(|b| self.is_root(b))
            .map(|b| b.name.as_str())
            .collect();
        for name in roots {
            self.walk(name, &mut seen, &mut out);
        }
        for branch in &self.branches {
            self.walk(&branch.name, &mut seen, &mut out);
        }
        out
    }

    fn is_root(&self, branch: &Branch) -> bool {
        branch.trunk
            || branch.parent.as_deref().is_none_or(|parent| !self.contains(parent))
    }

    fn walk(&self, name: &str, seen: &mut Vec<String>, out: &mut Vec<StackRow>) {
        if seen.iter().any(|s| s == name) {
            return;
        }
        let Some(branch) = self.get(name) else {
            return;
        };
        seen.push(name.to_owned());
        let parent = branch.parent.as_ref().filter(|p| seen.iter().any(|s| s == p.as_str())).cloned();
        out.push(StackRow { name: branch.name.clone(), parent });
        let children: Vec<String> = self
            .branches
            .iter()
            .filter(|b| b.parent.as_deref() == Some(name))
            .map(|b| b.name.clone())
            .collect();
        for child in children {
            self.walk(&child, seen, out);
        }
    }
}

/// A row in the stack tree. `parent` is set only when that branch is already listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackRow {
    pub name: String,
    pub parent: Option<String>,
}

/// `gt state` prints a JSON object keyed by branch name.
pub fn parse_state(stdout: &str) -> Result<StackState, String> {
    let json = extract_json(stdout).ok_or_else(|| {
        let snippet = stdout.trim();
        if snippet.is_empty() {
            "gt state returned no JSON".to_owned()
        } else {
            format!("gt state returned no JSON: {}", clip(snippet, 240))
        }
    })?;
    let value: Value = serde_json::from_str(json).map_err(|e| format!("could not parse gt state: {e}"))?;
    let map = value.as_object().ok_or_else(|| "gt state was not a JSON object".to_owned())?;
    let mut branches = Vec::new();
    for (name, value) in map {
        let Some(obj) = value.as_object() else {
            continue;
        };
        if !obj.contains_key("trunk") && !obj.contains_key("parents") && !obj.contains_key("needs_restack") && !obj.contains_key("needsRestack")
        {
            continue;
        }
        let trunk = obj.get("trunk").and_then(Value::as_bool).unwrap_or(false);
        let parent = if trunk { None } else { parent_ref(obj.get("parents")) };
        branches.push(Branch {
            name: name.clone(),
            parent,
            trunk,
            needs_restack: flag(obj, &["needs_restack", "needsRestack"]),
            frozen: flag(obj, &["frozen"]),
            pr: None,
        });
    }
    if branches.is_empty() {
        return Err("gt state did not list any branches".into());
    }
    Ok(StackState { branches })
}

/// Fill pull-request numbers from `gt log` text or a JSON log.
pub fn enrich(state: &mut StackState, log: &str) {
    if enrich_json(state, log) {
        return;
    }
    let names: Vec<String> = state.branches.iter().map(|b| b.name.clone()).collect();
    let mut current: Option<String> = None;
    for line in log.lines() {
        if let Some(name) = branch_on_line(line, &names) {
            current = Some(name);
        }
        if let (Some(name), Some(pr)) = (current.clone(), pull_request_number(line)) {
            if let Some(branch) = state.branches.iter_mut().find(|b| b.name == name) {
                if branch.pr.is_none() {
                    branch.pr = Some(pr);
                }
            }
        }
    }
}

fn enrich_json(state: &mut StackState, log: &str) -> bool {
    let Some(json) = extract_json(log) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(json) else {
        return false;
    };
    let Some(items) = value.as_array() else {
        return false;
    };
    let mut found = false;
    for item in items {
        let Some(name) = item.get("branch").or_else(|| item.get("name")).and_then(Value::as_str) else {
            continue;
        };
        let pr = item
            .get("pr")
            .and_then(|p| p.get("number"))
            .and_then(Value::as_u64)
            .or_else(|| item.get("prNumber").and_then(Value::as_u64));
        if let Some(branch) = state.branches.iter_mut().find(|b| b.name == name) {
            found = true;
            if let Some(pr) = pr {
                branch.pr = u32::try_from(pr).ok();
            }
        }
    }
    found
}

fn parent_ref(value: Option<&Value>) -> Option<String> {
    let first = value?.as_array()?.first()?;
    if let Some(name) = first.as_str() {
        return Some(name.to_owned());
    }
    first.get("ref").and_then(Value::as_str).map(str::to_owned)
}

fn flag(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> bool {
    keys.iter().any(|key| obj.get(*key).and_then(Value::as_bool).unwrap_or(false))
}

fn branch_on_line(line: &str, names: &[String]) -> Option<String> {
    let mut best: Option<&str> = None;
    for name in names {
        if mentions(line, name) && best.is_none_or(|prev| name.len() > prev.len()) {
            best = Some(name);
        }
    }
    best.map(str::to_owned)
}

fn mentions(line: &str, name: &str) -> bool {
    let bytes = line.as_bytes();
    let needle = name.as_bytes();
    if needle.is_empty() {
        return false;
    }
    let mut start = 0;
    while let Some(offset) = line[start..].find(name) {
        let at = start + offset;
        let before_ok = at == 0 || !is_name_char(bytes[at - 1]);
        let after = at + needle.len();
        let after_ok = after >= bytes.len() || !is_name_char(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
        start = at + 1;
    }
    false
}

fn is_name_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'.' | b'-')
}

fn pull_request_number(line: &str) -> Option<u32> {
    let hash = line.find('#')?;
    let rest = &line[hash + 1..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

pub fn extract_json(text: &str) -> Option<&str> {
    let start = text.find(['{', '['])?;
    let end = text.rfind(['}', ']'])?;
    (end >= start).then(|| &text[start..=end])
}

pub fn clip(text: &str, max: usize) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() + ch.len_utf8() > max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Reject values that `gt` would treat as flags or that git refuses.
pub fn check_branch_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.starts_with('-')
        || name.contains(['\n', '\r', '\0', ' '])
        || name.contains("..")
        || name.ends_with('/')
        || name.ends_with('.')
        || name.contains("//")
    {
        return Err(format!("invalid branch name: {name}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = r#"
info: ready
{
  "main": { "trunk": true },
  "feat/base": { "parents": [{ "ref": "main", "sha": "abc" }] },
  "feat/child": { "parents": [{ "ref": "feat/base", "sha": "def" }], "needs_restack": true, "frozen": true }
}
"#;

    #[test]
    fn parses_gt_state_and_orders_parents_first() {
        let state = parse_state(STATE).unwrap();
        let names: Vec<_> = state.rows().into_iter().map(|r| r.name).collect();
        assert_eq!(names, ["main", "feat/base", "feat/child"]);
        let child = state.get("feat/child").unwrap();
        assert!(child.needs_restack && child.frozen);
        assert_eq!(child.parent.as_deref(), Some("feat/base"));
        assert!(state.get("main").unwrap().trunk);
        assert!(state.rows()[1].parent.as_deref() == Some("main"));
        assert!(state.rows()[0].parent.is_none());
    }

    #[test]
    fn reads_pull_requests_from_the_log() {
        let mut state = parse_state(STATE).unwrap();
        enrich(
            &mut state,
            "◉ feat/child (needs restack)\n│ #45\n◯ feat/base\n│ #44 Ready\n◯ main\n",
        );
        assert_eq!(state.get("feat/child").unwrap().pr, Some(45));
        assert_eq!(state.get("feat/base").unwrap().pr, Some(44));
        assert_eq!(state.get("main").unwrap().pr, None);
    }

    #[test]
    fn reads_pull_requests_from_json_log() {
        let mut state = parse_state(STATE).unwrap();
        enrich(
            &mut state,
            r#"[{"branch":"feat/base","pr":{"number":44}},{"name":"feat/child","prNumber":45}]"#,
        );
        assert_eq!(state.get("feat/base").unwrap().pr, Some(44));
        assert_eq!(state.get("feat/child").unwrap().pr, Some(45));
    }

    #[test]
    fn rejects_flag_like_branch_names() {
        assert!(check_branch_name("--force").is_err());
        assert!(check_branch_name("feat/login").is_ok());
    }
}
