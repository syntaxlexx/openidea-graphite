//! Graphite for OpenIDEA. The tool window and commands call the `gt` CLI,
//! the same program the Graphite VS Code extension is built on.

mod gt;
mod model;

use gt::PROGRAM;
use model::{StackState, check_branch_name};
use openidea_plugin::views::{View, ViewEvent, Views};
use openidea_plugin::{
    Context, Error, Event, EventKind, Invocation, NotificationLevel, Plugin, ProcessOutput, Project, StatusItem,
    host, register_plugin,
};
use serde_json::{Value, json};

const LEFT: &str = "stack-left";
const RIGHT: &str = "stack-right";
const OUTPUT: &str = "Graphite";

#[derive(Default)]
struct Graphite {
    stack: Option<StackState>,
    load_error: Option<String>,
    current: Option<String>,
    changed_files: u32,
    files: Vec<String>,
    operation: Option<String>,
    open_view: Option<String>,
    applied_side: Option<String>,
}

/// Fields the sidebar page already collected, so the IDE does not ask again.
struct PageAction {
    message: Option<String>,
    name: Option<String>,
    onto: Option<String>,
    parent: Option<String>,
    commit: Option<bool>,
    confirmed: bool,
}

impl Plugin for Graphite {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        // Denied when the install grant predates the events capability. The panel
        // still opens; it refreshes when the user asks instead of on every change.
        let _ = host::subscribe(EventKind::VcsChanged);
        let _ = host::subscribe(EventKind::SettingsChanged);
        let _ = self.apply_sidebar();
        Ok(())
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        if events.iter().any(is_settings_change) {
            let _ = self.apply_sidebar();
        }
        if events.iter().any(|event| matches!(event, Event::VcsChanged(_))) {
            self.stack = None;
            self.load_error = None;
            if let Some(view) = self.open_view.clone() {
                self.push_state(&view, ctx);
            }
        }
    }

    fn run_command(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            "show" => {
                let view = self.apply_sidebar().unwrap_or(RIGHT);
                host::reveal_view(view)?;
                Ok(None)
            }
            "refresh" => {
                self.invalidate(ctx);
                Ok(None)
            }
            "auth" => {
                let _ = host::open_url("https://app.graphite.com/activate");
                host::open_terminal("Graphite auth", PROGRAM, &["auth".into()])?;
                Ok(None)
            }
            "split" => {
                host::open_terminal("Graphite split", PROGRAM, &["split".into()])?;
                Ok(None)
            }
            "reorder" => {
                host::open_terminal("Graphite reorder", PROGRAM, &["reorder".into()])?;
                Ok(None)
            }
            "log" => {
                let project = project(ctx)?;
                let out = exec(&project, &gt::argv("log", &[]), Some("Graphite: log"), true)?;
                host::output_reveal(OUTPUT)?;
                if out.status != Some(0) {
                    return Err(Error::Failed(gt::summarize(&out.stdout, &out.stderr)));
                }
                Ok(None)
            }
            "dash" => {
                let project = project(ctx)?;
                if let Err(error) = run(&project, "Graphite: dashboard", &gt::argv("dash", &[])) {
                    let _ = host::open_url("https://app.graphite.com/");
                    return Err(error);
                }
                Ok(None)
            }
            _ => self.mutate(id, ctx, arg),
        }
    }
}

impl Graphite {
    fn invalidate(&mut self, ctx: &Invocation) {
        self.stack = None;
        self.load_error = None;
        if let Some(view) = self.open_view.clone() {
            self.push_state(&view, ctx);
        }
    }

    fn mutate(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        self.mutate_with(id, ctx, arg, None)
    }

    fn mutate_with(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
        form: Option<&PageAction>,
    ) -> Result<Option<String>, Error> {
        let project = project(ctx)?;
        let current = self.current.clone().or_else(|| current_branch(&project).ok().flatten());
        let target = target_branch(ctx, arg)?;
        let args = command_args(id, &project, target.as_deref(), current.as_deref(), form)?;
        let title = format!("Graphite: {id}");
        run(&project, &title, &args)?;
        if matches!(id, "sync" | "submit" | "submit-update" | "restack" | "get") {
            host::notify(NotificationLevel::Info, "Graphite", &format!("{id} finished"));
        }
        self.invalidate(ctx);
        Ok(None)
    }

    /// Puts the stack on the left or right stripe from the Sidebar setting.
    fn apply_sidebar(&mut self) -> Result<&'static str, Error> {
        let view = active_view();
        if self.applied_side.as_deref() == Some(view) {
            return Ok(view);
        }
        let moved = self.applied_side.is_some();
        host::set_context("side", if view == LEFT { "left" } else { "right" })?;
        self.applied_side = Some(view.to_owned());
        if moved {
            let _ = host::reveal_view(view);
            self.open_view = Some(view.to_owned());
        }
        Ok(view)
    }
}

fn command_args(
    id: &str,
    project: &Project,
    target: Option<&str>,
    current: Option<&str>,
    form: Option<&PageAction>,
) -> Result<Vec<String>, Error> {
    match id {
        "sync" => {
            let delete_merged = host::setting_bool("syncDeleteMerged").unwrap_or(false);
            accept(
                form,
                "Sync trunk?",
                "gt sync pulls trunk, restacks branches that can restack cleanly, and cleans up merged branches.",
            )?;
            Ok(gt::sync(delete_merged))
        }
        "submit" | "submit-update" => {
            let stack = host::setting_bool("submitStack").unwrap_or(true);
            let draft = host::setting_bool("submitDraft").unwrap_or(false);
            let update_only = id == "submit-update";
            let branch = target.filter(|name| current != Some(*name));
            accept(
                form,
                "Submit pull requests?",
                "gt submit force-pushes with lease and creates or updates a pull request for each branch.",
            )?;
            gt::submit(branch, stack, draft, update_only).map_err(invalid)
        }
        "create" => {
            let (message, name, onto) = if let Some(form) = form {
                let message = form.message.as_deref().unwrap_or("").trim();
                if message.is_empty() {
                    return Err(invalid("a commit message is required"));
                }
                let name = form.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
                let onto = form
                    .onto
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| target.filter(|name| current != Some(*name)).map(str::to_owned));
                (message.to_owned(), name, onto)
            } else {
                let Some(message) = host::input("Commit message", None)? else {
                    return Err(Error::Cancelled);
                };
                let name = host::input("Branch name (leave empty to generate one)", None)?;
                let name = name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
                let onto = target.filter(|name| current != Some(*name)).map(str::to_owned);
                (message, name, onto)
            };
            gt::create(name.as_deref(), message.trim(), onto.as_deref()).map_err(invalid)
        }
        "modify" => {
            let commit = form
                .and_then(|form| form.commit)
                .unwrap_or_else(|| host::setting_string("modifyBehavior").as_deref() == Some("commit"));
            let message = if let Some(form) = form.filter(|_| commit) {
                let message = form.message.as_deref().unwrap_or("").trim();
                if message.is_empty() {
                    return Err(invalid("a commit message is required"));
                }
                Some(message.to_owned())
            } else if commit {
                let Some(message) = host::input("Commit message", None)? else {
                    return Err(Error::Cancelled);
                };
                Some(message)
            } else {
                None
            };
            if let Some(name) = target.filter(|name| current != Some(*name)) {
                accept(form, "Modify this branch?", &format!("Check out {name}, then amend or commit onto it."))?;
                run(project, "Graphite: checkout", &gt::checkout(name).map_err(invalid)?)?;
            }
            gt::modify(message.as_deref(), None, commit).map_err(invalid)
        }
        "checkout" => {
            let name = target.ok_or_else(|| Error::Failed("Select a branch to check out.".into()))?;
            gt::checkout(name).map_err(invalid)
        }
        "up" => Ok(gt::steps("up", 1)),
        "down" => Ok(gt::steps("down", 1)),
        "top" => Ok(gt::argv("top", &[])),
        "bottom" => Ok(gt::argv("bottom", &[])),
        "restack" => Ok(gt::argv("restack", &[])),
        "move" => {
            let source = target.or(current).ok_or_else(|| Error::Failed("Select a branch to move.".into()))?;
            let onto = if let Some(onto) = form.and_then(|form| form.onto.as_deref()) {
                onto.to_owned()
            } else {
                let Some(onto) = host::input("New parent branch", None)? else {
                    return Err(Error::Cancelled);
                };
                onto
            };
            gt::move_onto(source, onto.trim()).map_err(invalid)
        }
        "fold" => {
            accept(form, "Fold into parent?", "gt fold combines the current branch into its parent.")?;
            Ok(gt::argv("fold", &[]))
        }
        "pop" => {
            accept(form, "Pop the current branch?", "gt pop deletes the current branch and leaves its changes in the working tree.")?;
            Ok(gt::argv("pop", &[]))
        }
        "squash" => {
            accept(form, "Squash this branch?", "gt squash combines every commit on the current branch into one.")?;
            Ok(gt::argv("squash", &["--no-edit"]))
        }
        "absorb" => {
            accept(form, "Absorb staged changes?", "gt absorb amends downstack commits that own each hunk.")?;
            Ok(gt::argv("absorb", &["--all", "--force"]))
        }
        "undo" => {
            accept(form, "Undo the last Graphite command?", "gt undo restores the previous stack mutation in this worktree.")?;
            Ok(gt::argv("undo", &["--force"]))
        }
        "track" => {
            let branch = target.or(current).ok_or_else(|| Error::Failed("Select a branch to track.".into()))?;
            let parent = if let Some(parent) = form.and_then(|form| form.parent.as_deref()) {
                parent.to_owned()
            } else {
                let Some(parent) = host::input("Parent branch", current)? else {
                    return Err(Error::Cancelled);
                };
                parent
            };
            gt::track(branch, parent.trim()).map_err(invalid)
        }
        "untrack" => {
            let branch = target.or(current).ok_or_else(|| Error::Failed("Select a branch to untrack.".into()))?;
            accept(form, "Stop tracking this branch?", "Children of the branch are untracked too.")?;
            gt::named("untrack", branch, &["--force"]).map_err(invalid)
        }
        "get" => {
            let branch = if let Some(branch) = form.and_then(|form| form.name.as_deref()) {
                branch.to_owned()
            } else {
                let Some(branch) = host::input("Branch or pull request number", target)? else {
                    return Err(Error::Cancelled);
                };
                branch
            };
            let branch = branch.trim();
            if branch.is_empty() {
                return Err(invalid("enter a branch name or pull request number"));
            }
            if !branch.chars().all(|c| c.is_ascii_digit()) {
                check_branch_name(branch).map_err(invalid)?;
            }
            Ok(gt::argv("get", &[branch]))
        }
        "freeze" => {
            let branch = target.or(current).ok_or_else(|| Error::Failed("Select a branch to freeze.".into()))?;
            gt::named("freeze", branch, &[]).map_err(invalid)
        }
        "unfreeze" => {
            let branch = target.or(current).ok_or_else(|| Error::Failed("Select a branch to unfreeze.".into()))?;
            gt::named("unfreeze", branch, &[]).map_err(invalid)
        }
        "delete" => {
            let branch = target.ok_or_else(|| Error::Failed("Select a branch to delete.".into()))?;
            accept(form, "Delete this branch?", &format!("gt delete removes {branch} locally. An open pull request is left open."))?;
            gt::named("delete", branch, &["--force"]).map_err(invalid)
        }
        "pr" => {
            let branch = target.or(current).ok_or_else(|| Error::Failed("Select a branch with a pull request.".into()))?;
            gt::named("pr", branch, &[]).map_err(invalid)
        }
        "continue" => Ok(gt::argv("continue", &["--all"])),
        "abort" => {
            accept(form, "Abort the current rebase?", "gt abort stops the Graphite command that paused on a conflict.")?;
            Ok(gt::argv("abort", &["--force"]))
        }
        "init" => {
            let trunk = if let Some(trunk) = form.and_then(|form| form.name.as_deref()) {
                trunk.to_owned()
            } else {
                let Some(trunk) = host::input("Trunk branch", Some("main"))? else {
                    return Err(Error::Cancelled);
                };
                trunk
            };
            check_branch_name(trunk.trim()).map_err(invalid)?;
            Ok(gt::argv("init", &["--trunk", trunk.trim()]))
        }
        _ => Err(Error::NotFound(format!("command {id}"))),
    }
}

fn accept(form: Option<&PageAction>, title: &str, body: &str) -> Result<(), Error> {
    if form.is_some_and(|form| form.confirmed) {
        return Ok(());
    }
    if host::confirm(title, body)? { Ok(()) } else { Err(Error::Cancelled) }
}

fn target_branch(ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    if let Some(git) = ctx.git_action_context() {
        if let Some(branch) = git.branch {
            if branch.remote {
                return Err(Error::Failed("Fetch a remote branch with Graphite: Get.".into()));
            }
            check_branch_name(&branch.name).map_err(invalid)?;
            return Ok(Some(branch.name));
        }
    }
    match arg.and_then(|key| key.strip_prefix("branch:")) {
        Some(name) => {
            check_branch_name(name).map_err(invalid)?;
            Ok(Some(name.to_owned()))
        }
        None => Ok(None),
    }
}

impl Views for Graphite {
    fn render(&mut self, _view: &str, _viewport: Option<openidea_plugin::views::Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        Ok(View::message("Graphite is open in the sidebar."))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if !is_stack_view(view) {
            return Ok(());
        }
        let ViewEvent::Message(text) = event else {
            return Ok(());
        };
        self.open_view = Some(view.to_owned());
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let op = value.get("op").and_then(Value::as_str).unwrap_or("");
        match op {
            "ready" | "refresh" => {
                self.stack = None;
                self.load_error = None;
                self.push_state(view, ctx);
            }
            "info" => {
                if let Some(branch) = value.get("branch").and_then(Value::as_str) {
                    self.post_info(view, ctx, branch);
                }
            }
            _ if !op.is_empty() => self.run_page(view, ctx, op, &value),
            _ => {}
        }
        Ok(())
    }
}

impl Graphite {
    fn ensure_loaded(&mut self, project: &Project) {
        if self.stack.is_some() || self.load_error.is_some() {
            return;
        }
        match load_stack(project) {
            Ok(stack) => self.stack = Some(stack),
            Err(error) => self.load_error = Some(error),
        }
    }

    fn update_chrome(&self) {
        let text = match &self.current {
            Some(branch) => format!("gt {branch}"),
            None => "gt".into(),
        };
        host::set_status_item(
            "branch",
            &StatusItem { text, tooltip: Some("Open the Graphite stack".into()), command: Some("show".into()) },
        );
        let restacks = self.stack.as_ref().map(|s| s.branches.iter().filter(|b| b.needs_restack).count()).unwrap_or(0);
        let badge = (restacks > 0).then(|| restacks.to_string());
        let active = active_view();
        let _ = host::set_view_badge(active, badge.as_deref());
        let _ = host::set_view_badge(if active == LEFT { RIGHT } else { LEFT }, None);
    }

    fn push_state(&mut self, view: &str, ctx: &Invocation) {
        self.read_repo(ctx);
        if let Some(project) = ctx.project() {
            self.ensure_loaded(&project);
        } else {
            self.load_error = Some("Open a project to see its Graphite stack.".into());
        }
        self.update_chrome();
        let branches = self.stack.as_ref().map(|stack| {
            let mut rows = stack.rows();
            rows.reverse();
            rows.into_iter()
                .filter_map(|row| {
                    let branch = stack.get(&row.name)?;
                    Some(json!({
                        "name": branch.name,
                        "parent": branch.parent,
                        "trunk": branch.trunk,
                        "needsRestack": branch.needs_restack,
                        "frozen": branch.frozen,
                        "pr": branch.pr,
                        "current": self.current.as_deref() == Some(branch.name.as_str()),
                    }))
                })
                .collect::<Vec<_>>()
        });
        let status = match &self.stack {
            Some(stack) => status_line(stack, self.current.as_deref(), self.operation.as_deref()),
            None => self.load_error.clone().unwrap_or_else(|| "gt".into()),
        };
        self.post(
            view,
            &json!({
                "type": "state",
                "side": if active_view() == LEFT { "left" } else { "right" },
                "current": self.current,
                "changedFiles": self.changed_files,
                "files": self.files,
                "operation": self.operation,
                "error": self.load_error,
                "status": status,
                "modifyCommit": host::setting_string("modifyBehavior").as_deref() == Some("commit"),
                "branches": branches.unwrap_or_default(),
            }),
        );
    }

    fn post_info(&self, view: &str, ctx: &Invocation, branch: &str) {
        let text = match ctx.project() {
            Some(project) => {
                let mut text = read_info(&project, branch, false);
                let stat = read_info(&project, branch, true);
                if !stat.is_empty() {
                    text.push_str("\n\n");
                    text.push_str(&stat);
                }
                text
            }
            None => "Open a project first.".into(),
        };
        self.post(view, &json!({ "type": "info", "branch": branch, "text": text }));
    }

    fn run_page(&mut self, view: &str, ctx: &Invocation, op: &str, value: &Value) {
        let form = page_action(value);
        let branch = value.get("branch").and_then(Value::as_str).map(|name| format!("branch:{name}"));
        match self.mutate_with(op, ctx, branch.as_deref(), Some(&form)) {
            Ok(_) => {}
            Err(Error::Cancelled) => self.push_state(view, ctx),
            Err(error) => {
                self.post(view, &json!({ "type": "error", "message": error.to_string() }));
                self.push_state(view, ctx);
            }
        }
    }

    fn post(&self, view: &str, value: &Value) {
        if let Ok(text) = serde_json::to_string(value) {
            let _ = host::post_view_message(view, &text);
        }
    }

    fn read_repo(&mut self, ctx: &Invocation) {
        let Some(project) = ctx.project() else {
            return;
        };
        match project.vcs_status() {
            Ok(Some(status)) => {
                self.current = status.branch;
                self.changed_files = status.changed_files;
                self.operation = status.operation;
                self.files = uncommitted_files(&project).unwrap_or_default();
                self.load_error = None;
            }
            Ok(None) => self.load_error = Some("This project is not a Git repository.".into()),
            Err(Error::Denied(_)) => {
                self.load_error = Some("Allow Graphite to read Git status for this project.".into());
            }
            Err(error) => self.load_error = Some(error.to_string()),
        }
    }
}

fn load_stack(project: &Project) -> Result<StackState, String> {
    let _task = host::begin_task("Graphite: read stack", false);
    let state = exec(project, &gt::argv("state", &[]), None, false).map_err(|e| e.to_string())?;
    if state.status != Some(0) {
        return Err(explain_failure(&state));
    }
    let mut stack = model::parse_state(&state.stdout)?;
    if let Ok(log) = exec(project, &gt::argv("log", &[]), None, false) {
        if log.status == Some(0) {
            model::enrich(&mut stack, &log.stdout);
        }
    }
    Ok(stack)
}

fn explain_failure(out: &ProcessOutput) -> String {
    let summary = gt::summarize(&out.stdout, &out.stderr);
    let lower = summary.to_ascii_lowercase();
    if lower.contains("not found") || lower.contains("not recognized") || lower.contains("no such file") {
        return "Install the Graphite CLI and allow this plugin to run gt. https://graphite.com/docs/cli-overview".into();
    }
    if lower.contains("auth") || lower.contains("not authenticated") {
        return format!("{summary}\n\nRun Graphite: Authenticate, or open https://app.graphite.com/activate");
    }
    if lower.contains("trunk") && (lower.contains("init") || lower.contains("initialize") || lower.contains("no trunk")) {
        return format!("{summary}\n\nRun Graphite: Initialize and choose the trunk branch.");
    }
    summary
}

fn read_info(project: &Project, branch: &str, stat: bool) -> String {
    let args = match gt::info(branch, stat) {
        Ok(args) => args,
        Err(error) => return error,
    };
    match exec(project, &args, Some("Graphite: branch info"), false) {
        Ok(out) if out.status == Some(0) => clip_text(&out.stdout),
        Ok(out) => gt::summarize(&out.stdout, &out.stderr),
        Err(error) => error.to_string(),
    }
}

fn uncommitted_files(project: &Project) -> Result<Vec<String>, Error> {
    let Some(draft) = host::pending_commit()? else {
        return Ok(Vec::new());
    };
    let root = project.root()?;
    Ok(draft
        .changes
        .iter()
        .map(|change| format!("{}\t{}", change.status, strip_prefix(&change.path, &root)))
        .collect())
}

fn strip_prefix<'a>(path: &'a str, root: &str) -> &'a str {
    let rest = path.strip_prefix(root).unwrap_or(path);
    rest.trim_start_matches(['/', '\\'])
}

fn current_branch(project: &Project) -> Result<Option<String>, Error> {
    Ok(project.vcs_status()?.and_then(|status| status.branch))
}

fn project(ctx: &Invocation) -> Result<Project, Error> {
    ctx.project().ok_or_else(|| Error::Failed("Open a project first.".into()))
}

fn run(project: &Project, title: &str, args: &[String]) -> Result<ProcessOutput, Error> {
    let out = exec(project, args, Some(title), true)?;
    if out.status != Some(0) {
        return Err(Error::Failed(gt::summarize(&out.stdout, &out.stderr)));
    }
    Ok(out)
}

fn exec(project: &Project, args: &[String], title: Option<&str>, log: bool) -> Result<ProcessOutput, Error> {
    let task = title.map(|title| host::begin_task(title, true));
    if task.as_ref().is_some_and(|task| task.is_cancelled()) {
        return Err(Error::Cancelled);
    }
    let out = match project.run_process(PROGRAM, args, None) {
        Ok(out) => out,
        Err(Error::Denied(_)) => {
            return Err(Error::Failed(
                "Allow this plugin to run gt (Settings › Plugins › Graphite › Permissions).".into(),
            ));
        }
        Err(error) => return Err(error),
    };
    drop(task);
    if log {
        let mut text = format!("$ gt {}\n", args.join(" "));
        text.push_str(&out.stdout);
        if !out.stderr.is_empty() {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&out.stderr);
        }
        if !text.ends_with('\n') {
            text.push('\n');
        }
        let _ = host::output_append(OUTPUT, &clip_text(&text));
    }
    Ok(out)
}

fn status_line(stack: &StackState, current: Option<&str>, operation: Option<&str>) -> String {
    let mut text = format!("{} branches", stack.branches.len());
    if let Some(current) = current {
        text.push_str(" · ");
        text.push_str(current);
    }
    if let Some(operation) = operation {
        text.push_str(" · ");
        text.push_str(operation);
    }
    text
}

fn clip_text(text: &str) -> String {
    model::clip(text, 64 * 1024)
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

fn active_view() -> &'static str {
    view_for_side(host::setting_string("sidebar").as_deref())
}

fn view_for_side(side: Option<&str>) -> &'static str {
    if side == Some("left") { LEFT } else { RIGHT }
}

fn is_stack_view(view: &str) -> bool {
    view == LEFT || view == RIGHT
}

fn is_settings_change(event: &Event) -> bool {
    matches!(event, Event::Other { kind, .. } if kind == "settings-changed")
}

fn page_action(value: &Value) -> PageAction {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    PageAction {
        message: text("message"),
        name: text("name"),
        onto: text("onto"),
        parent: text("parent"),
        commit: value.get("commit").and_then(Value::as_bool),
        confirmed: value.get("confirmed").and_then(Value::as_bool).unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use super::view_for_side;

    #[test]
    fn sidebar_defaults_to_the_right_stripe() {
        assert_eq!(view_for_side(None), "stack-right");
        assert_eq!(view_for_side(Some("right")), "stack-right");
        assert_eq!(view_for_side(Some("left")), "stack-left");
    }
}

register_plugin!(Graphite, views);
