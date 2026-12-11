//! Graphite for OpenIDEA. The tool window and commands call the `gt` CLI,
//! the same program the Graphite VS Code extension is built on.

mod gt;
mod model;

use gt::PROGRAM;
use model::{StackState, check_branch_name};
use openidea_plugin::details::{Details, Pane, Tab};
use openidea_plugin::views::{Body, Button, TreeItem, View, ViewEvent, Views};
use openidea_plugin::{
    Context, Error, Event, EventKind, Invocation, NotificationLevel, Plugin, ProcessOutput, Project, StatusItem,
    host, register_plugin,
};

const VIEW: &str = "stack";
const OUTPUT: &str = "Graphite";

#[derive(Default)]
struct Graphite {
    stack: Option<StackState>,
    load_error: Option<String>,
    selected: Option<String>,
    current: Option<String>,
    changed_files: u32,
    operation: Option<String>,
}

impl Plugin for Graphite {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        host::subscribe(EventKind::VcsChanged)?;
        Ok(())
    }

    fn handle_events(&mut self, events: &[Event], _ctx: &Invocation) {
        if events.iter().any(|event| matches!(event, Event::VcsChanged(_))) {
            self.stack = None;
            self.load_error = None;
            let _ = host::refresh_view(VIEW);
        }
    }

    fn run_command(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            "show" => {
                host::reveal_view(VIEW)?;
                Ok(None)
            }
            "refresh" => {
                self.invalidate();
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
    fn invalidate(&mut self) {
        self.stack = None;
        self.load_error = None;
        let _ = host::refresh_view(VIEW);
    }

    fn mutate(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let project = project(ctx)?;
        let current = self.current.clone().or_else(|| current_branch(&project).ok().flatten());
        let target = target_branch(ctx, arg)?;
        let args = command_args(id, &project, target.as_deref(), current.as_deref())?;
        let title = format!("Graphite: {id}");
        run(&project, &title, &args)?;
        if matches!(id, "sync" | "submit" | "submit-update" | "restack" | "get") {
            host::notify(NotificationLevel::Info, "Graphite", &format!("{id} finished"));
        }
        self.invalidate();
        Ok(None)
    }
}

fn command_args(
    id: &str,
    project: &Project,
    target: Option<&str>,
    current: Option<&str>,
) -> Result<Vec<String>, Error> {
    match id {
        "sync" => {
            let delete_merged = host::setting_bool("syncDeleteMerged").unwrap_or(false);
            if !host::confirm(
                "Sync trunk?",
                "gt sync pulls trunk, restacks branches that can restack cleanly, and cleans up merged branches.",
            )? {
                return Err(Error::Cancelled);
            }
            Ok(gt::sync(delete_merged))
        }
        "submit" | "submit-update" => {
            let stack = host::setting_bool("submitStack").unwrap_or(true);
            let draft = host::setting_bool("submitDraft").unwrap_or(false);
            let update_only = id == "submit-update";
            let branch = target.filter(|name| current != Some(*name));
            if !host::confirm(
                "Submit pull requests?",
                "gt submit force-pushes with lease and creates or updates a pull request for each branch.",
            )? {
                return Err(Error::Cancelled);
            }
            gt::submit(branch, stack, draft, update_only).map_err(invalid)
        }
        "create" => {
            let Some(message) = host::input("Commit message", None)? else {
                return Err(Error::Cancelled);
            };
            let name = host::input("Branch name (leave empty to generate one)", None)?;
            let name = name.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let onto = target.filter(|name| current != Some(*name));
            gt::create(name, message.trim(), onto).map_err(invalid)
        }
        "modify" => {
            let commit = host::setting_string("modifyBehavior").as_deref() == Some("commit");
            let message = if commit {
                let Some(message) = host::input("Commit message", None)? else {
                    return Err(Error::Cancelled);
                };
                Some(message)
            } else {
                None
            };
            if let Some(name) = target.filter(|name| current != Some(*name)) {
                if !host::confirm("Modify this branch?", &format!("Check out {name}, then amend or commit onto it."))? {
                    return Err(Error::Cancelled);
                }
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
            let Some(onto) = host::input("New parent branch", None)? else {
                return Err(Error::Cancelled);
            };
            gt::move_onto(source, onto.trim()).map_err(invalid)
        }
        "fold" => {
            confirm_branch("Fold into parent?", "gt fold combines the current branch into its parent.")?;
            Ok(gt::argv("fold", &[]))
        }
        "pop" => {
            confirm_branch("Pop the current branch?", "gt pop deletes the current branch and leaves its changes in the working tree.")?;
            Ok(gt::argv("pop", &[]))
        }
        "squash" => {
            confirm_branch("Squash this branch?", "gt squash combines every commit on the current branch into one.")?;
            Ok(gt::argv("squash", &["--no-edit"]))
        }
        "absorb" => {
            confirm_branch("Absorb staged changes?", "gt absorb amends downstack commits that own each hunk.")?;
            Ok(gt::argv("absorb", &["--all", "--force"]))
        }
        "undo" => {
            confirm_branch("Undo the last Graphite command?", "gt undo restores the previous stack mutation in this worktree.")?;
            Ok(gt::argv("undo", &["--force"]))
        }
        "track" => {
            let branch = target.or(current).ok_or_else(|| Error::Failed("Select a branch to track.".into()))?;
            let Some(parent) = host::input("Parent branch", current)? else {
                return Err(Error::Cancelled);
            };
            gt::track(branch, parent.trim()).map_err(invalid)
        }
        "untrack" => {
            let branch = target.or(current).ok_or_else(|| Error::Failed("Select a branch to untrack.".into()))?;
            confirm_branch("Stop tracking this branch?", "Children of the branch are untracked too.")?;
            gt::named("untrack", branch, &["--force"]).map_err(invalid)
        }
        "get" => {
            let Some(branch) = host::input("Branch or pull request number", target)? else {
                return Err(Error::Cancelled);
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
            if !host::confirm("Delete this branch?", &format!("gt delete removes {branch} locally. An open pull request is left open."))? {
                return Err(Error::Cancelled);
            }
            gt::named("delete", branch, &["--force"]).map_err(invalid)
        }
        "pr" => {
            let branch = target.or(current).ok_or_else(|| Error::Failed("Select a branch with a pull request.".into()))?;
            gt::named("pr", branch, &[]).map_err(invalid)
        }
        "continue" => Ok(gt::argv("continue", &["--all"])),
        "abort" => {
            confirm_branch("Abort the current rebase?", "gt abort stops the Graphite command that paused on a conflict.")?;
            Ok(gt::argv("abort", &["--force"]))
        }
        "init" => {
            let Some(trunk) = host::input("Trunk branch", Some("main"))? else {
                return Err(Error::Cancelled);
            };
            check_branch_name(trunk.trim()).map_err(invalid)?;
            Ok(gt::argv("init", &["--trunk", trunk.trim()]))
        }
        _ => Err(Error::NotFound(format!("command {id}"))),
    }
}

fn confirm_branch(title: &str, body: &str) -> Result<(), Error> {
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
    fn render(&mut self, view: &str, _viewport: Option<openidea_plugin::views::Viewport>, ctx: &Invocation) -> Result<View, Error> {
        if view != VIEW {
            return Ok(View::message("Unknown view"));
        }
        let Some(project) = ctx.project() else {
            return Ok(View::message("Open a project to see its Graphite stack."));
        };
        match project.vcs_status() {
            Ok(Some(status)) => {
                self.current = status.branch;
                self.changed_files = status.changed_files;
                self.operation = status.operation;
            }
            Ok(None) => return Ok(View::message("This project is not a Git repository.")),
            Err(Error::Denied(_)) => {
                return Ok(View::message("Allow Graphite to read Git status for this project."));
            }
            Err(error) => return Ok(View::message(&error.to_string())),
        }
        self.ensure_loaded(&project);
        self.update_chrome();

        if let Some(error) = &self.load_error {
            return Ok(self.toolbar(View::message(error)).status("gt"));
        }
        let Some(stack) = self.stack.clone() else {
            return Ok(View::message("The stack is empty."));
        };

        let mut items = Vec::new();
        if self.changed_files > 0 {
            let detail = if self.changed_files == 1 {
                "1 file".to_owned()
            } else {
                format!("{} files", self.changed_files)
            };
            items.push(TreeItem::new("uncommitted", "Uncommitted changes").icon("edit").detail(&detail));
        }
        let current = self.current.clone();
        for row in stack.rows() {
            let branch = stack.get(&row.name);
            let mut item = TreeItem::new(&format!("branch:{}", row.name), &row.name).icon(icon_for(
                branch.map(|b| b.needs_restack).unwrap_or(false),
                current.as_deref() == Some(row.name.as_str()),
            ));
            if let Some(parent) = &row.parent {
                item = item.parent(&format!("branch:{parent}"));
            }
            if let Some(detail) = branch.and_then(|b| branch_detail(b, current.as_deref() == Some(b.name.as_str()))) {
                item = item.detail(&detail);
            }
            items.push(item);
        }
        let status = status_line(&stack, self.current.as_deref(), self.operation.as_deref());
        Ok(self.toolbar(View::new(Body::Tree(items))).status(&status))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view != VIEW {
            return Ok(());
        }
        match event {
            ViewEvent::Select(key) => self.selected = Some(key),
            ViewEvent::Activate(key) => {
                self.selected = Some(key.clone());
                if key.starts_with("branch:") {
                    self.run_command("checkout", ctx, Some(&key))?;
                }
            }
            ViewEvent::Button(id) => {
                let selected = match id.as_str() {
                    "create" | "modify" | "move" | "delete" | "freeze" | "unfreeze" | "track" | "untrack" | "pr" => {
                        self.selected.clone()
                    }
                    _ => None,
                };
                self.run_command(&id, ctx, selected.as_deref())?;
            }
            _ => {}
        }
        Ok(())
    }
}

impl Details for Graphite {
    fn detail(&mut self, view: &str, key: &str, ctx: &Invocation) -> Result<Vec<Tab>, Error> {
        if view != VIEW {
            return Ok(vec![Tab::new("empty", "Details", Pane::Message("Nothing selected.".into()))]);
        }
        let Some(project) = ctx.project() else {
            return Ok(vec![Tab::new("empty", "Details", Pane::Message("Open a project.".into()))]);
        };
        if key == "uncommitted" {
            return Ok(vec![Tab::new("changes", "Changes", Pane::Text(uncommitted_text(&project)?))]);
        }
        let Some(name) = key.strip_prefix("branch:") else {
            return Ok(vec![Tab::new("empty", "Details", Pane::Message("Select a branch.".into()))]);
        };
        let info = read_info(&project, name, false);
        let stat = read_info(&project, name, true);
        Ok(vec![
            Tab::new("info", "Branch", Pane::Text(info)),
            Tab::new("changes", "Changes", Pane::Text(stat)),
        ])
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
        let _ = host::set_view_badge(VIEW, (restacks > 0).then(|| restacks.to_string()).as_deref());
    }

    fn toolbar(&self, view: View) -> View {
        let mut view = view
            .button(Button::new("refresh", "Refresh").icon("refresh"))
            .button(Button::new("sync", "Sync").icon("upload"))
            .button(Button::new("submit", "Submit").icon("commit"))
            .button(Button::new("create", "Create").icon("add"))
            .button(Button::new("modify", "Modify").icon("edit"));
        if self.operation.is_some() {
            view = view
                .button(Button::new("continue", "Continue").icon("run"))
                .button(Button::new("abort", "Abort").icon("stop"));
        }
        view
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

fn uncommitted_text(project: &Project) -> Result<String, Error> {
    let Some(draft) = host::pending_commit()? else {
        return Ok("No commit is being prepared.".into());
    };
    if draft.changes.is_empty() {
        return Ok("Working tree is clean.".into());
    }
    let root = project.root()?;
    let mut text = String::new();
    if !draft.message.is_empty() {
        text.push_str(&draft.message);
        text.push_str("\n\n");
    }
    for change in &draft.changes {
        text.push_str(&change.status);
        text.push('\t');
        text.push_str(strip_prefix(&change.path, &root));
        text.push('\n');
    }
    Ok(text)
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

fn icon_for(needs_restack: bool, current: bool) -> &'static str {
    if needs_restack {
        "warning"
    } else if current {
        "arrowRight"
    } else {
        "branch"
    }
}

fn branch_detail(branch: &model::Branch, current: bool) -> Option<String> {
    let mut parts = Vec::new();
    if current {
        parts.push("current".into());
    }
    if branch.trunk {
        parts.push("trunk".into());
    }
    if let Some(pr) = branch.pr {
        parts.push(format!("#{pr}"));
    }
    if branch.needs_restack {
        parts.push("needs restack".into());
    }
    if branch.frozen {
        parts.push("frozen".into());
    }
    if parts.is_empty() { None } else { Some(parts.join(" · ")) }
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

register_plugin!(Graphite, views, details);
