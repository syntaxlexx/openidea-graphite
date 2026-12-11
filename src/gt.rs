//! Argument lists for the Graphite CLI. Every list is one argv vector, never a shell line.

use crate::model::check_branch_name;

pub const PROGRAM: &str = "gt";

/// Global flags plus a subcommand. `--no-interactive` skips prompts the IDE cannot answer.
/// The command as the status line shows it. `--no-interactive` is omitted; it is on every call.
pub fn display(args: &[String]) -> String {
    let mut parts = vec!["gt".to_string()];
    for arg in args.iter().filter(|arg| arg.as_str() != "--no-interactive") {
        parts.push(quote(arg));
    }
    parts.join(" ")
}

fn quote(arg: &str) -> String {
    if arg.is_empty() || arg.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '\\')) {
        format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

pub fn argv(command: &str, rest: &[&str]) -> Vec<String> {
    let mut args = Vec::with_capacity(rest.len() + 2);
    args.push("--no-interactive".into());
    args.push(command.into());
    args.extend(rest.iter().map(|s| (*s).to_string()));
    args
}

pub fn submit(branch: Option<&str>, stack: bool, draft: bool, update_only: bool, open_pr: bool) -> Result<Vec<String>, String> {
    let mut rest = Vec::new();
    if let Some(branch) = branch {
        check_branch_name(branch)?;
        rest.push("--branch");
        rest.push(branch);
    }
    if stack {
        rest.push("--stack");
    } else {
        rest.push("--no-stack");
    }
    rest.push("--no-edit");
    if draft {
        rest.push("--draft");
    }
    if update_only {
        rest.push("--update-only");
    }
    rest.push(if open_pr { "--view" } else { "--no-view" });
    Ok(argv("submit", &rest))
}

pub fn create(name: Option<&str>, message: &str, onto: Option<&str>, all: bool) -> Result<Vec<String>, String> {
    if message.trim().is_empty() {
        return Err("a commit message is required".into());
    }
    let mut rest = Vec::new();
    if let Some(name) = name {
        check_branch_name(name)?;
        rest.push(name);
    }
    if all {
        rest.push("--all");
    }
    rest.extend(["--message", message]);
    if let Some(onto) = onto {
        check_branch_name(onto)?;
        rest.extend(["--onto", onto]);
    }
    Ok(argv("create", &rest))
}

pub fn modify(message: Option<&str>, into: Option<&str>, commit: bool, all: bool) -> Result<Vec<String>, String> {
    let mut rest = Vec::new();
    if all {
        rest.push("--all");
    }
    if commit {
        rest.push("--commit");
        let message = message.unwrap_or("");
        if message.trim().is_empty() {
            return Err("a commit message is required".into());
        }
        rest.extend(["--message", message]);
    }
    if let Some(into) = into {
        check_branch_name(into)?;
        rest.extend(["--into", into]);
    }
    Ok(argv("modify", &rest))
}

pub fn checkout(branch: &str) -> Result<Vec<String>, String> {
    check_branch_name(branch)?;
    Ok(argv("checkout", &[branch]))
}

pub fn sync(delete_merged: bool) -> Vec<String> {
    if delete_merged {
        argv("sync", &["--force", "--delete-all"])
    } else {
        argv("sync", &["--force"])
    }
}

pub fn steps(command: &str, steps: u32) -> Vec<String> {
    let n = steps.clamp(1, 50).to_string();
    argv(command, &["--steps", &n])
}

pub fn named(command: &str, branch: &str, extra: &[&str]) -> Result<Vec<String>, String> {
    check_branch_name(branch)?;
    let mut rest = vec![branch];
    rest.extend(extra);
    Ok(argv(command, &rest))
}

pub fn track(branch: &str, parent: &str) -> Result<Vec<String>, String> {
    check_branch_name(branch)?;
    check_branch_name(parent)?;
    Ok(argv("track", &[branch, "--parent", parent]))
}

pub fn move_onto(source: &str, onto: &str) -> Result<Vec<String>, String> {
    check_branch_name(source)?;
    check_branch_name(onto)?;
    Ok(argv("move", &["--source", source, "--onto", onto]))
}

/// Last useful lines of a failed `gt` run, for a notification.
pub fn summarize(stdout: &str, stderr: &str) -> String {
    let text = if stderr.trim().is_empty() { stdout } else { stderr };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "gt exited with an error".into();
    }
    crate::model::clip(trimmed, 500)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submit_matches_the_cli_workflow() {
        let args = submit(Some("feat/login"), true, true, false, true).unwrap();
        assert_eq!(
            args,
            [
                "--no-interactive",
                "submit",
                "--branch",
                "feat/login",
                "--stack",
                "--no-edit",
                "--draft",
                "--view"
            ]
        );
    }

    #[test]
    fn update_only_skips_new_pull_requests() {
        let args = submit(None, true, false, true, false).unwrap();
        assert!(args.iter().any(|a| a == "--update-only"));
        assert!(args.iter().any(|a| a == "--no-view"));
        assert!(!args.iter().any(|a| a == "--no-stack"));
        assert!(args.windows(2).any(|w| w[0] == "--no-interactive" && w[1] == "submit"));
    }

    #[test]
    fn create_can_stack_onto_another_branch() {
        let args = create(Some("feat/next"), "add login", Some("feat/base"), true).unwrap();
        assert_eq!(
            args,
            ["--no-interactive", "create", "feat/next", "--all", "--message", "add login", "--onto", "feat/base"]
        );
    }

    #[test]
    fn display_drops_the_interactive_flag_and_quotes_messages() {
        let args = create(None, "updated composer dependencies", None, true).unwrap();
        assert_eq!(display(&args), "gt create --all --message \"updated composer dependencies\"");
        assert_eq!(display(&["--no-interactive".into(), "add".into(), "--all".into()]), "gt add --all");
    }

    #[test]
    fn modify_commit_needs_a_message() {
        assert!(modify(Some("  "), None, true, true).is_err());
        let args = modify(None, None, false, true).unwrap();
        assert_eq!(args, ["--no-interactive", "modify", "--all"]);
    }
}
