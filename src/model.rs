//! Stack graph read from `gt state` and pull-request hints from `gt log`.

use serde_json::Value;

/// One tracked branch in the Graphite metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub parent: Option<String>,
    /// Parent commit recorded by `gt state`, used when the parent ref does not resolve.
    pub parent_sha: Option<String>,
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
        let (parent, parent_sha) = if trunk { (None, None) } else { parent_edge(obj.get("parents")) };
        branches.push(Branch {
            name: name.clone(),
            parent,
            parent_sha,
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

fn parent_edge(value: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(first) = value.and_then(Value::as_array).and_then(|items| items.first()) else {
        return (None, None);
    };
    if let Some(name) = first.as_str() {
        return (Some(name.to_owned()), None);
    }
    let name = first.get("ref").and_then(Value::as_str).map(str::to_owned);
    let sha = first.get("sha").and_then(Value::as_str).filter(|sha| is_sha(sha)).map(str::to_owned);
    (name, sha)
}

fn is_sha(sha: &str) -> bool {
    sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit())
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

/// `git diff --name-status -z` as `status\tpath` rows.
pub fn parse_name_status(text: &str) -> Vec<String> {
    let mut parts = text.split('\0').filter(|part| !part.is_empty());
    let mut files = Vec::new();
    while let Some(code) = parts.next() {
        let letter = code.as_bytes().first().copied().unwrap_or(b'M');
        let renamed = matches!(letter, b'R' | b'C');
        let first = parts.next().unwrap_or("");
        let path = if renamed { parts.next().unwrap_or(first) } else { first };
        if path.is_empty() {
            continue;
        }
        let status = match letter {
            b'A' => "added",
            b'D' => "deleted",
            b'R' | b'C' => "renamed",
            b'T' => "type-changed",
            _ => "modified",
        };
        files.push(format!("{status}\t{path}"));
    }
    files
}

/// Line-oriented `git diff --name-status` (`M\tpath`, `R100\told\tnew`).
pub fn parse_name_status_lines(text: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('\t');
        let Some(code) = parts.next() else { continue };
        let letter = code.as_bytes().first().copied().unwrap_or(b'M');
        let renamed = matches!(letter, b'R' | b'C');
        let path = if renamed { parts.nth(1) } else { parts.next() };
        let Some(path) = path.filter(|path| !path.is_empty()) else { continue };
        let status = match letter {
            b'A' => "added",
            b'D' => "deleted",
            b'R' | b'C' => "renamed",
            b'T' => "type-changed",
            _ => "modified",
        };
        files.push(format!("{status}\t{path}"));
    }
    files
}

/// `git status --porcelain=v1 -z` as `status\tpath` rows.
/// A rename is `renamed\tdestination\tsource`. With `-z`, Git prints the new path
/// first and the old path second (`R  new.txt\0old.txt\0`), the reverse of
/// `git diff --name-status -z`.
pub fn parse_porcelain(text: &str) -> Vec<String> {
    let mut parts = text.split('\0').filter(|part| !part.is_empty());
    let mut files = Vec::new();
    while let Some(head) = parts.next() {
        let Some(status) = head.get(..2) else { continue };
        let path = head.get(3..).unwrap_or("");
        let renamed = status.as_bytes().iter().any(|byte| matches!(byte, b'R' | b'C'));
        let source = if renamed { parts.next().filter(|path| !path.is_empty()) } else { None };
        if path.is_empty() {
            continue;
        }
        let mut row = format!("{}\t{path}", porcelain_status(status));
        if let Some(source) = source {
            row.push('\t');
            row.push_str(source);
        }
        files.push(row);
    }
    files
}

fn porcelain_status(xy: &str) -> &'static str {
    let bytes = xy.as_bytes();
    let index = bytes.first().copied().unwrap_or(b' ');
    let work = bytes.get(1).copied().unwrap_or(b' ');
    if index == b'?' || work == b'?' {
        "untracked"
    } else if index == b'A' || work == b'A' {
        "added"
    } else if index == b'D' || work == b'D' {
        "deleted"
    } else if matches!(index, b'R' | b'C') || matches!(work, b'R' | b'C') {
        "renamed"
    } else if index == b'T' || work == b'T' {
        "type-changed"
    } else {
        "modified"
    }
}

/// File paths from `git diff` when `git status` cannot be run. Untracked files are absent.
pub fn parse_diff_files(diff: &str) -> Vec<String> {
    let mut files = Vec::new();
    let mut path = None;
    let mut status = "modified";
    let flush = |files: &mut Vec<String>, path: &mut Option<String>, status: &str| {
        if let Some(path) = path.take() {
            files.push(format!("{status}\t{path}"));
        }
    };
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush(&mut files, &mut path, status);
            status = "modified";
            path = diff_new_path(rest).map(str::to_owned);
        } else if line.starts_with("new file mode") {
            status = "added";
        } else if line.starts_with("deleted file mode") {
            status = "deleted";
        } else if line.starts_with("rename from ") {
            status = "renamed";
        }
    }
    flush(&mut files, &mut path, status);
    files
}

/// The `b/` path of a `diff --git a/… b/…` header. Paths with spaces use the last ` b/`.
fn diff_new_path(header: &str) -> Option<&str> {
    let start = header.rfind(" b/")?;
    let path = &header[start + 3..];
    if path.is_empty() || path == "/dev/null" { None } else { Some(path) }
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
    fn name_status_lists_a_branch_diff() {
        let text = "M\0src/lib.rs\0A\0notes.txt\0D\0gone.txt\0R100\0old.txt\0new.txt\0";
        assert_eq!(
            parse_name_status(text),
            ["modified\tsrc/lib.rs", "added\tnotes.txt", "deleted\tgone.txt", "renamed\tnew.txt"]
        );
    }

    #[test]
    fn porcelain_lists_unstaged_and_untracked_files() {
        let text = " M src/lib.rs\0?? notes.txt\0A  added.txt\0 D gone.txt\0R  new.txt\0old.txt\0";
        assert_eq!(
            parse_porcelain(text),
            [
                "modified\tsrc/lib.rs",
                "untracked\tnotes.txt",
                "added\tadded.txt",
                "deleted\tgone.txt",
                "renamed\tnew.txt\told.txt",
            ]
        );
    }

    #[test]
    fn diff_headers_name_changed_files() {
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
index 111..222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
diff --git a/new.txt b/new.txt
new file mode 100644
diff --git a/old.txt b/gone.txt
deleted file mode 100644
";
        assert_eq!(
            parse_diff_files(diff),
            ["modified\tsrc/lib.rs", "added\tnew.txt", "deleted\tgone.txt"]
        );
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
