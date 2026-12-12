# Graphite for OpenIDEA

An OpenIDEA plugin (`syntaxlexx.graphite-stacks`) that drives the [Graphite CLI](https://graphite.com/docs/cli-overview) the same way the Graphite VS Code extension does. The **Graphite: stacked PRs** tool window shows the stack from `gt state`, with pull-request numbers from `gt log`.

**Uncommitted changes** stays at the top of the rail. Its file list comes from `git status` and updates when you save. Added, untracked, deleted, and renamed files are colored differently. **+** and **−** select or clear every file; they do not commit. **Create** and **Modify** commit only the checked files. Modify is hidden on trunk and turns off while a new branch title is being typed. The trash icon asks before it discards everything with `git reset --hard` and `git clean -fd`.

Click a branch to see the files it changed (`git diff` against its parent). **Check out** is the only action on that sheet. Click a committed file to open the parent-versus-branch diff. The file icon on the right opens the file itself. Double-click a branch in the rail to check it out.

Right-click the top branch and choose **Delete branch & stage files** to run `gt pop` and stage that branch's files back into uncommitted changes. The entry is disabled once the branch has a pull request. The next tip can be removed the same way.

The toolbar icon beside Refresh submits the whole stack with prompts disabled (`gt submit --stack --no-edit --no-interactive`). Sync, the Tools menu, Find Action, and the Git branch menus call `gt` in the project root. Every `gt` invocation passes `--no-interactive`. Split, reorder, and authenticate open a terminal, because those commands need an interactive `gt`.

Conflicted rebases add **Continue** (`gt continue --all`) and **Abort** (`gt abort --force`). Command output is written to the **Graphite** output channel. The footer of the tool window shows the last command.

## Permissions

The install page asks for these capabilities:

| Capability | Why |
| --- | --- |
| `process:gt` | Read the stack (`gt state`, `gt log`) and run Graphite commands: create, modify, submit, sync, checkout, restack, and `gt pop` when deleting an unsubmitted branch. The host runs the `gt` binary directly, not a shell. |
| `process:git` | The host runs the `git` binary directly, not a shell. `gt` does not change the index or worktree for these actions. `git status`, `git diff`, and `git show` read uncommitted files, the files a branch changed, and blob contents for the diff view. Create and Modify run `git reset` and then `git add` on the checked paths, including both sides of a rename, so the index contains only that selection. After `gt pop`, `git add` stages the files that command left behind. Discard asks in the panel first, then runs `git reset --hard`, which restores tracked files in the index and worktree, and `git clean -fd`, which deletes untracked files and directories. |
| `project.read` | Find the project root so `gt` and `git` run in that repository, and open files and diffs inside it. |
| `vcs.read` | Read the checked-out branch and whether a rebase is in progress. |
| `events` | Refresh the file list when a file is saved or the repository changes, and move the tool window when the Sidebar setting changes. |

Point the `gt` and `git` permissions at those binaries if they are not on `PATH`.

## Requirements

Install `gt` and sign in (`gt auth`, token from [app.graphite.com/activate](https://app.graphite.com/activate)).

Settings › Plugins › Graphite: visual Git for stacked PRs:

- **Sidebar** — left or right tool window
- **Modify behavior** — amend the current commit, or add a new one
- **Submit the whole stack** — `gt submit --stack` or `--no-stack` for the Submit command. The toolbar icon always submits the whole stack
- **Open new pull requests as drafts** — `gt submit --draft`
- **Open the pull request after submit** — `gt submit --view` or `--no-view`
- **Delete merged branches on sync** — adds `--delete-all`

## Build and load

```sh
cargo install --locked --git https://github.com/l0ng-ai/openidea --tag v0.1.59 ide-host --bin openidea-plugin
cargo test
openidea-plugin build
openidea-plugin link
```

Then reload plugins in the IDE. `cargo test` covers stack parsing and the argv for create, modify, and submit. `openidea-plugin build` produces `dist/plugin.wasm`.

The plugin targets OpenIDEA API 1.21 (`engines.openidea = "^1.21"`).

To install a package file, pack from this directory and use Settings › Plugins › Install Plugin from Package File…:

```sh
openidea-plugin pack .
```

A signed package for the community marketplace uses `--key <file> --publisher syntaxlexx`. The publisher id is `syntaxlexx` because the plugin id is `syntaxlexx.graphite-stacks`.
