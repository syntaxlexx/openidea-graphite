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
    /// Last `gt` invocation the panel ran, and whether it exited cleanly.
    last_command: Option<String>,
    last_ok: bool,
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
    /// `Some` overrides the Submit stack setting. The toolbar always submits the whole stack.
    stack: Option<bool>,
    /// Set by the stack view's Sync menu. `None` follows the Sync setting.
    delete: Option<bool>,
    /// Paths the uncommitted sheet included. `None` means stage everything.
    paths: Option<Vec<String>>,
    confirmed: bool,
}

impl Plugin for Graphite {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        // Denied when the install grant predates the events capability. The panel
        // still opens; it refreshes when the user asks instead of on every change.
        let _ = host::subscribe(EventKind::VcsChanged);
        let _ = host::subscribe(EventKind::FileSaved);
        let _ = host::subscribe(EventKind::FilesChanged);
        let _ = host::subscribe(EventKind::SettingsChanged);
        let _ = self.apply_sidebar();
        Ok(())
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        if events.iter().any(is_settings_change) {
            let _ = self.apply_sidebar();
        }
        if events.iter().any(is_worktree_change) {
            let before = self.current.clone();
            self.read_repo(ctx);
            let reload = self.current != before || (self.stack.is_none() && self.load_error.is_none());
            if let Some(view) = self.open_view.clone() {
                if reload {
                    if let Some(project) = ctx.project() {
                        self.ensure_loaded(&project);
                    }
                }
                self.publish(&view);
            } else {
                self.update_chrome();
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
        // `self.current` lags an external checkout until the VCS event arrives.
        // A mutation has to read the worktree or it will act on the panel's branch.
        let current = match current_branch(&project) {
            Ok(branch) => {
                self.current = branch.clone();
                branch
            }
            Err(_) => self.current.clone(),
        };
        let target = target_branch(ctx, arg)?;
        if matches!(id, "create" | "modify") {
            if let Some(paths) = form.and_then(|form| form.paths.as_deref()) {
                stage_selected(&project, paths)?;
            }
        }
        let mut pop_paths = None;
        if id == "pop" {
            if self.stack.is_none() {
                self.ensure_loaded(&project);
            }
            let name = target.as_deref().or(current.as_deref());
            if let (Some(name), Some(stack)) = (name, self.stack.as_ref()) {
                let branch = stack.get(name);
                let trunk = branch.is_some_and(|branch| branch.trunk);
                let submitted = branch.is_some_and(|branch| branch.pr.is_some());
                let has_children = stack.branches.iter().any(|branch| branch.parent.as_deref() == Some(name));
                if submitted {
                    return Err(Error::Failed("This branch is submitted, so it stays in the stack.".into()));
                }
                if trunk || has_children {
                    return Err(Error::Failed("Only the top unsubmitted branch can be deleted.".into()));
                }
                if let Some(branch) = branch.cloned() {
                    pop_paths = Some(branch_change_paths(&project, &branch, name));
                }
            }
        }
        let args = command_args(id, &project, target.as_deref(), current.as_deref(), form)?;
        if id == "modify" && current.as_deref().is_some_and(|name| self.stack.as_ref().and_then(|stack| stack.get(name)).is_some_and(|branch| branch.trunk)) {
            return Err(Error::Failed("Modify applies to a branch stacked on trunk, not the trunk branch itself.".into()));
        }
        self.last_command = Some(gt::display(&args));
        self.last_ok = false;
        let title = format!("Graphite: {id}");
        run(&project, &title, &args)?;
        if id == "pop" {
            if let Some(paths) = pop_paths.filter(|paths| !paths.is_empty()) {
                if let Err(error) = git_add(&project, &paths) {
                    self.invalidate(ctx);
                    return Err(error);
                }
                self.last_command = Some(format!("{} && git add", gt::display(&args)));
            }
        }
        self.last_ok = true;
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
            let delete_merged = form
                .and_then(|form| form.delete)
                .unwrap_or_else(|| host::setting_bool("syncDeleteMerged").unwrap_or(false));
            accept(
                form,
                "Sync trunk?",
                "gt sync pulls trunk, restacks branches that can restack cleanly, and cleans up merged branches.",
            )?;
            Ok(gt::sync(delete_merged))
        }
        "submit" | "submit-update" => {
            let stack = form
                .and_then(|form| form.stack)
                .unwrap_or_else(|| host::setting_bool("submitStack").unwrap_or(true));
            let draft = host::setting_bool("submitDraft").unwrap_or(false);
            let open_pr = host::setting_bool("submitOpenPr").unwrap_or(false);
            let update_only = id == "submit-update";
            let branch = target.filter(|name| current != Some(*name));
            accept(
                form,
                "Submit pull requests?",
                "gt submit force-pushes with lease and creates or updates a pull request for each branch.",
            )?;
            gt::submit(branch, stack, draft, update_only, open_pr).map_err(invalid)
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
            gt::create(name.as_deref(), message.trim(), onto.as_deref(), form.and_then(|form| form.paths.as_ref()).is_none())
                .map_err(invalid)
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
            gt::modify(message.as_deref(), None, commit, form.and_then(|form| form.paths.as_ref()).is_none()).map_err(invalid)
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
            accept(
                form,
                "Delete this branch?",
                "gt pop deletes an unsubmitted branch and stages its files as uncommitted changes.",
            )?;
            // `gt pop` deletes HEAD and takes no branch argument. Check out the
            // requested branch unless the repository is already on it. The panel
            // cache must not skip this; it can still name the previous branch.
            let checked_out = current_branch(project).ok().flatten();
            if let Some(name) = target.filter(|name| checked_out.as_deref() != Some(*name)) {
                run(project, "Graphite: checkout", &gt::checkout(name).map_err(invalid)?)?;
            }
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
                    self.post_branch_files(view, ctx, branch);
                }
            }
            "open" => {
                if let Some(path) = value.get("path").and_then(Value::as_str) {
                    if !is_project_path(path) {
                        return Ok(());
                    }
                    let result = if let Some(branch) = value.get("branch").and_then(Value::as_str) {
                        self.open_branch_file(ctx, branch, path)
                    } else {
                        host::open_editor(path, None)
                    };
                    if let Err(error) = result {
                        self.post(view, &json!({ "type": "error", "message": error.to_string() }));
                    }
                }
            }
            "settings" => {
                let _ = host::open_settings(None);
            }
            "stage" | "unstage" | "discard" => {
                if let Err(error) = self.git_worktree(view, ctx, op) {
                    self.post(
                        view,
                        &json!({ "type": "error", "message": error.to_string(), "command": self.last_command }),
                    );
                    self.publish(view);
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
        self.publish(view);
    }

    fn publish(&self, view: &str) {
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
                "command": self.last_command,
                "commandOk": self.last_ok,
                "operation": self.operation,
                "error": self.load_error,
                "status": status,
                "modifyCommit": host::setting_string("modifyBehavior").as_deref() == Some("commit"),
                "openPr": host::setting_bool("submitOpenPr").unwrap_or(false),
                "branches": branches.unwrap_or_default(),
            }),
        );
    }

    fn post_branch_files(&mut self, view: &str, ctx: &Invocation, branch: &str) {
        if check_branch_name(branch).is_err() {
            return;
        }
        let Some(project) = ctx.project() else {
            return;
        };
        if self.stack.is_none() {
            self.ensure_loaded(&project);
        }
        let meta = self.stack.as_ref().and_then(|stack| stack.get(branch)).cloned();
        let (files, error) = match meta {
            Some(meta) => branch_files(&project, &meta, branch),
            None => (Vec::new(), Some(format!("{branch} is not in the Graphite stack"))),
        };
        self.post(view, &json!({ "type": "files", "branch": branch, "files": files, "error": error }));
    }

    /// The file as the branch changed it, against its parent, in the diff viewer.
    fn open_branch_file(&mut self, ctx: &Invocation, branch: &str, path: &str) -> Result<(), Error> {
        check_branch_name(branch).map_err(Error::Failed)?;
        let project = project(ctx)?;
        if self.stack.is_none() {
            self.ensure_loaded(&project);
        }
        let Some(meta) = self.stack.as_ref().and_then(|stack| stack.get(branch)).cloned() else {
            return Err(Error::Failed(format!("{branch} is not in the Graphite stack")));
        };
        let Some(parent) = meta.parent.clone() else {
            return host::open_editor(path, None);
        };
        let left = match show_blob(&project, &parent, path) {
            Ok(text) => text,
            Err(_) => match meta.parent_sha.as_deref() {
                Some(sha) => show_blob(&project, sha, path)?,
                None => return Err(Error::Failed(format!("could not read {path} at {parent}"))),
            },
        };
        let right = show_blob(&project, branch, path)?;
        if left.is_none() && right.is_none() {
            return Err(Error::Failed(format!("{path} is not in {parent} or {branch}")));
        }
        host::open_file_diff(
            &openidea_plugin::FileDiff {
                left,
                right,
                left_label: Some(parent),
                right_label: Some(branch.to_owned()),
                title: Some(path.to_owned()),
            },
            Some(path),
        )
    }

    fn git_worktree(&mut self, view: &str, ctx: &Invocation, op: &str) -> Result<(), Error> {
        let project = project(ctx)?;
        let commands: &[&[&str]] = match op {
            "stage" => &[&["add", "--all"]],
            "unstage" => &[&["restore", "--staged", "."]],
            "discard" => &[&["reset", "--hard"], &["clean", "-fd"]],
            _ => return Ok(()),
        };
        for args in commands {
            let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            self.last_command = Some(format!("git {}", owned.join(" ")));
            self.last_ok = false;
            let out = project.run_process("git", &owned, None)?;
            if out.status != Some(0) {
                return Err(Error::Failed(gt::summarize(&out.stdout, &out.stderr)));
            }
            self.last_ok = true;
        }
        if op == "discard" {
            self.last_command = Some("git reset --hard && git clean -fd".into());
        }
        self.read_repo(ctx);
        self.publish(view);
        Ok(())
    }

    fn run_page(&mut self, view: &str, ctx: &Invocation, op: &str, value: &Value) {
        let form = page_action(value);
        let branch = value.get("branch").and_then(Value::as_str).map(|name| format!("branch:{name}"));
        match self.mutate_with(op, ctx, branch.as_deref(), Some(&form)) {
            Ok(_) => {}
            Err(Error::Cancelled) => self.push_state(view, ctx),
            Err(error) => {
                self.post(
                    view,
                    &json!({ "type": "error", "message": error.to_string(), "command": self.last_command }),
                );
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
                self.operation = status.operation;
                match working_tree_files(&project) {
                    Some(files) => {
                        self.changed_files = u32::try_from(files.len()).unwrap_or(u32::MAX);
                        self.files = files;
                    }
                    None => {
                        self.changed_files = status.changed_files;
                        self.files.clear();
                    }
                }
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

fn branch_change_paths(project: &Project, meta: &model::Branch, branch: &str) -> Vec<String> {
    branch_files(project, meta, branch)
        .0
        .into_iter()
        .filter_map(|row| {
            let path = row.split_once('\t').map(|(_, path)| path).unwrap_or(row.as_str());
            is_project_path(path).then(|| path.to_owned())
        })
        .collect()
}

fn git_add(project: &Project, paths: &[String]) -> Result<(), Error> {
    let mut add = vec!["add".to_string(), "--".to_string()];
    add.extend(paths.iter().cloned());
    let out = project.run_process("git", &add, None)?;
    if out.status != Some(0) {
        return Err(Error::Failed(gt::summarize(&out.stdout, &out.stderr)));
    }
    Ok(())
}

fn branch_files(project: &Project, meta: &model::Branch, branch: &str) -> (Vec<String>, Option<String>) {
    let mut specs: Vec<Vec<String>> = Vec::new();
    if let Some(parent) = meta.parent.as_deref() {
        specs.push(vec![parent.to_owned(), branch.to_owned()]);
        specs.push(vec![format!("{parent}..{branch}")]);
    }
    if let Some(sha) = meta.parent_sha.as_deref() {
        specs.push(vec![sha.to_owned(), branch.to_owned()]);
    }
    if specs.is_empty() {
        return (Vec::new(), None);
    }
    let mut last_error = None;
    for spec in specs {
        match diff_name_status(project, &spec) {
            Ok(files) if !files.is_empty() => return (files, None),
            Ok(_) => {}
            Err(error) => last_error = Some(error),
        }
    }
    (Vec::new(), last_error)
}

fn diff_name_status(project: &Project, spec: &[String]) -> Result<Vec<String>, String> {
    let mut args = vec!["diff".to_string(), "--name-status".to_string(), "-z".to_string(), "--find-renames".to_string()];
    args.extend(spec.iter().cloned());
    args.push("--".to_string());
    match project.run_process("git", &args, None) {
        Ok(out) if out.status == Some(0) => {
            let files = model::parse_name_status(&out.stdout);
            if !files.is_empty() || !out.stdout.contains('\n') {
                return Ok(files);
            }
            Ok(model::parse_name_status_lines(&out.stdout))
        }
        Ok(out) => Err(gt::summarize(&out.stdout, &out.stderr)),
        Err(error) => Err(error.to_string()),
    }
}

fn working_tree_files(project: &Project) -> Option<Vec<String>> {
    let args = [
        "status".to_string(),
        "--porcelain=v1".to_string(),
        "-z".to_string(),
        "--untracked-files=all".to_string(),
    ];
    if let Ok(out) = project.run_process("git", &args, None) {
        if out.status == Some(0) {
            return Some(model::parse_porcelain(&out.stdout));
        }
    }
    project.vcs_diff(None, None).ok().flatten().map(|diff| model::parse_diff_files(&diff))
}

fn is_worktree_change(event: &Event) -> bool {
    matches!(event, Event::VcsChanged(_) | Event::FileSaved(_) | Event::FilesChanged(_))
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
        stack: value.get("stack").and_then(Value::as_bool),
        paths: value.get("paths").and_then(Value::as_array).map(|items| {
            items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect()
        }),
        delete: value.get("delete").and_then(Value::as_bool),
        confirmed: value.get("confirmed").and_then(Value::as_bool).unwrap_or(false),
    }
}

fn show_blob(project: &Project, rev: &str, path: &str) -> Result<Option<String>, Error> {
    let args = ["--no-pager".to_string(), "show".to_string(), format!("{rev}:{path}")];
    let out = project.run_process("git", &args, None)?;
    if out.status == Some(0) {
        if out.stdout.contains('\0') {
            return Err(Error::Failed(format!("{path} is binary")));
        }
        return Ok(Some(out.stdout));
    }
    let err = format!("{}{}", out.stderr, out.stdout).to_ascii_lowercase();
    if err.contains("does not exist") || err.contains("exists on disk") {
        return Ok(None);
    }
    Err(Error::Failed(gt::summarize(&out.stdout, &out.stderr)))
}

fn stage_selected(project: &Project, paths: &[String]) -> Result<(), Error> {
    if paths.is_empty() {
        return Err(Error::Failed("Select at least one file.".into()));
    }
    for path in paths {
        if !is_project_path(path) {
            return Err(Error::Failed(format!("{path} is not a file in this project")));
        }
    }
    let reset = ["reset".to_string(), "-q".to_string()];
    let out = project.run_process("git", &reset, None)?;
    if out.status != Some(0) {
        return Err(Error::Failed(gt::summarize(&out.stdout, &out.stderr)));
    }
    let mut add = vec!["add".to_string(), "--".to_string()];
    add.extend(paths.iter().cloned());
    let out = project.run_process("git", &add, None)?;
    if out.status != Some(0) {
        return Err(Error::Failed(gt::summarize(&out.stdout, &out.stderr)));
    }
    Ok(())
}

fn is_project_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with(['/', '\\'])
        && !path.contains("..")
        && !path.contains('\0')
        && path.chars().nth(1) != Some(':')
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use openidea_plugin::mock::MockHost;
    use openidea_plugin::views::{ViewEvent, Views};
    use openidea_plugin::{ProcessOutput, RepositoryStatus};

    use super::view_for_side;
    use super::Graphite;

    const STACK: &str = r#"{
  "main": { "trunk": true },
  "feature-a": { "parents": [{ "ref": "main", "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }] },
  "feature-b": { "parents": [{ "ref": "main", "sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" }] }
}"#;

    #[test]
    fn sidebar_defaults_to_the_right_stripe() {
        assert_eq!(view_for_side(None), "stack-right");
        assert_eq!(view_for_side(Some("right")), "stack-right");
        assert_eq!(view_for_side(Some("left")), "stack-left");
    }

    #[test]
    fn file_open_stays_inside_the_project() {
        assert!(super::is_project_path("apps/public/Preferences.tsx"));
        assert!(!super::is_project_path("../secret"));
        assert!(!super::is_project_path("/etc/passwd"));
        assert!(!super::is_project_path("C:/Windows"));
    }

    /// Delete branch & stage files after the panel loaded, without a VCS event in between.
    fn pop_feature_a(checked_out: &str) -> (Vec<Vec<String>>, Option<String>) {
        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "vcs.read",
            "events",
            "process:gt",
            "process:git",
        ]);
        let head = Rc::new(RefCell::new("feature-a".to_owned()));
        let popped_on = Rc::new(RefCell::new(None));
        let head_gt = Rc::clone(&head);
        let popped_gt = Rc::clone(&popped_on);
        mock.on_process("gt", move |args, _| {
            let command = args.get(1).map(String::as_str);
            if command == Some("checkout") {
                if let Some(name) = args.get(2) {
                    *head_gt.borrow_mut() = name.clone();
                }
            }
            if command == Some("pop") {
                *popped_gt.borrow_mut() = Some(head_gt.borrow().clone());
            }
            let stdout = if command == Some("state") { STACK.to_owned() } else { String::new() };
            Ok(ProcessOutput { status: Some(0), stdout, stderr: String::new() })
        });
        mock.on_process("git", |_, _| Ok(ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() }));
        mock.set_vcs_status(Some(RepositoryStatus { branch: Some("feature-a".into()), ..RepositoryStatus::default() }));

        let mut plugin = Graphite::default();
        let ctx = mock.invocation();
        Views::handle(&mut plugin, "stack-right", ViewEvent::Message(r#"{"op":"ready"}"#.into()), &ctx).unwrap();
        let loaded = mock
            .view_messages()
            .into_iter()
            .rev()
            .find(|(_, body)| body.contains("\"type\":\"state\""))
            .map(|(_, body)| body)
            .expect("ready publishes the stack");
        assert!(loaded.contains("\"current\":\"feature-a\""), "{loaded}");
        assert!(loaded.contains("\"name\":\"feature-a\"") && loaded.contains("\"name\":\"feature-b\""), "{loaded}");

        if checked_out != "feature-a" {
            *head.borrow_mut() = checked_out.to_owned();
            mock.set_vcs_status(Some(RepositoryStatus {
                branch: Some(checked_out.into()),
                ..RepositoryStatus::default()
            }));
        }
        let ctx = mock.invocation();
        Views::handle(
            &mut plugin,
            "stack-right",
            ViewEvent::Message(r#"{"op":"pop","branch":"feature-a","confirmed":true}"#.into()),
            &ctx,
        )
        .unwrap();
        if let Some((_, body)) = mock.view_messages().into_iter().find(|(_, body)| body.contains("\"type\":\"error\"")) {
            panic!("pop failed: {body}");
        }
        let commands = mock
            .process_runs()
            .into_iter()
            .filter(|run| run.program == "gt")
            .map(|run| run.args)
            .collect();
        let popped_on = popped_on.borrow().clone();
        (commands, popped_on)
    }

    #[test]
    fn pop_checks_out_the_requested_branch_after_an_external_checkout() {
        let (commands, popped_on) = pop_feature_a("feature-b");
        let checkout = commands.iter().position(|args| args.get(1).map(String::as_str) == Some("checkout"));
        let pop = commands.iter().position(|args| args.get(1).map(String::as_str) == Some("pop"));
        let checkout = checkout.expect("checkout feature-a before pop");
        let pop = pop.expect("gt pop");
        assert!(checkout < pop, "{commands:?}");
        assert_eq!(commands[checkout].get(2).map(String::as_str), Some("feature-a"));
        assert_eq!(popped_on.as_deref(), Some("feature-a"));
    }

    #[test]
    fn pop_targets_the_loaded_branch_when_the_checkout_is_unchanged() {
        let (commands, popped_on) = pop_feature_a("feature-a");
        assert!(
            commands.iter().all(|args| args.get(1).map(String::as_str) != Some("checkout")),
            "{commands:?}"
        );
        assert!(commands.iter().any(|args| args.get(1).map(String::as_str) == Some("pop")), "{commands:?}");
        assert_eq!(popped_on.as_deref(), Some("feature-a"));
    }

    #[test]
    fn create_restages_both_sides_of_a_real_rename() {
        let repo = std::env::temp_dir().join(format!("graphite-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).expect("temp repo");
        let _cleanup = RemoveOnDrop(&repo);

        fn git(repo: &std::path::Path, args: &[&str]) -> std::process::Output {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .expect("git");
            assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
            out
        }

        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "t"]);
        git(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("old.txt"), "hello rename\n").unwrap();
        git(&repo, &["add", "--", "old.txt"]);
        git(&repo, &["commit", "-m", "init"]);
        git(&repo, &["mv", "old.txt", "new.txt"]);
        let porcelain = String::from_utf8(
            git(&repo, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]).stdout,
        )
        .unwrap();
        assert_eq!(porcelain, "R  new.txt\0old.txt\0");

        let repo_for_plugin = repo.clone();
        let mock = MockHost::install().with_capabilities(&[
            "project.read",
            "vcs.read",
            "events",
            "process:gt",
            "process:git",
        ]);
        mock.on_process("git", move |args, _| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo_for_plugin)
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .expect("git");
            Ok(ProcessOutput {
                status: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            })
        });
        mock.on_process("gt", |args, _| {
            let stdout = if args.get(1).map(String::as_str) == Some("state") {
                r#"{"main":{"trunk":true}}"#.to_owned()
            } else {
                String::new()
            };
            Ok(ProcessOutput { status: Some(0), stdout, stderr: String::new() })
        });
        mock.set_vcs_status(Some(RepositoryStatus { branch: Some("main".into()), ..RepositoryStatus::default() }));

        let mut plugin = Graphite::default();
        let ctx = mock.invocation();
        Views::handle(&mut plugin, "stack-right", ViewEvent::Message(r#"{"op":"ready"}"#.into()), &ctx).unwrap();
        let loaded = mock
            .view_messages()
            .into_iter()
            .rev()
            .find(|(_, body)| body.contains("\"type\":\"state\""))
            .map(|(_, body)| body)
            .expect("ready publishes the stack");
        let value: serde_json::Value = serde_json::from_str(&loaded).unwrap();
        let row = value["files"]
            .as_array()
            .and_then(|files| files.iter().find_map(|file| file.as_str().filter(|row| row.starts_with("renamed\t"))))
            .expect("rename row")
            .to_owned();
        let mut parts = row.split('\t');
        assert_eq!(parts.next(), Some("renamed"));
        let destination = parts.next().unwrap();
        let source = parts.next().expect("rename keeps its source");
        assert_eq!((destination, source), ("new.txt", "old.txt"));

        let message = serde_json::json!({
            "op": "create",
            "confirmed": true,
            "message": "keep the rename",
            "paths": [destination, source],
        })
        .to_string();
        let ctx = mock.invocation();
        Views::handle(&mut plugin, "stack-right", ViewEvent::Message(message), &ctx).unwrap();
        if let Some((_, body)) = mock.view_messages().into_iter().find(|(_, body)| body.contains("\"type\":\"error\"")) {
            panic!("create failed: {body}");
        }
        let add = mock
            .process_runs()
            .into_iter()
            .find(|run| run.program == "git" && run.args.first().map(String::as_str) == Some("add"))
            .expect("git add");
        assert_eq!(add.args.iter().map(String::as_str).collect::<Vec<_>>(), ["add", "--", "new.txt", "old.txt"]);

        let after = String::from_utf8(git(&repo, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]).stdout).unwrap();
        assert_eq!(after, "R  new.txt\0old.txt\0");
        let blob = String::from_utf8(git(&repo, &["show", ":new.txt"]).stdout).unwrap();
        assert_eq!(blob, "hello rename\n");
    }

    struct RemoveOnDrop<'a>(&'a std::path::Path);
    impl Drop for RemoveOnDrop<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0);
        }
    }
}

register_plugin!(Graphite, views);
