# Graphite for OpenIDEA

An OpenIDEA plugin that drives the [Graphite CLI](https://graphite.com/docs/cli-overview) the same way the Graphite VS Code extension does. The extension is a view over `gt`; this plugin is that view inside OpenIDEA.

The **Graphite** tool window shows the stack from `gt state` (pull-request numbers from `gt log` when they are present). Double-click a branch to check it out. The pane beside the tree runs `gt info` and `gt info --stat`. Uncommitted changes come from the IDE's commit draft.

Toolbar actions, Find Action, the Tools menu, and the Git branch menus call `gt` in the project root:

| Action | CLI |
| --- | --- |
| Create | `gt create --all --message …` (on top of the selected branch with `--onto` when it is not checked out) |
| Modify | `gt modify --all`, or `gt modify --commit --all --message …` when Modify behavior is Commit |
| Submit | `gt submit --stack --no-edit` (drafts and "this branch only" follow Settings) |
| Sync | `gt sync --force` |
| Restack, up/down, top/bottom, fold, squash, absorb, move, track, get, freeze, undo | the matching `gt` command, with `--no-interactive` |
| Split, reorder, authenticate | a terminal, because those commands need an interactive `gt` |

Conflicted rebases add **Continue** (`gt continue --all`) and **Abort** (`gt abort --force`). Command output is written to the **Graphite** output channel.

## Requirements

Install `gt` and sign in (`gt auth`, token from [app.graphite.com/activate](https://app.graphite.com/activate)). The plugin asks for permission to run `gt` and to read the Git repository. Point the `gt` permission at the `gt` binary if it is not on `PATH`.

Settings › Plugins › Graphite:

- **Modify behavior** — amend the current commit, or add a new one
- **Submit the whole stack** — `gt submit --stack` or `--no-stack`
- **Open new pull requests as drafts**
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
