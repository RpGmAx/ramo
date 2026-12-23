<p align="center">
  <img src="assets/ramo.svg" width="120" alt="Ramo's icon: an olive branch, three leaves and three olives, on ochre">
</p>

<h1 align="center">Ramo</h1>

<p align="center">
  The git tool that goes with your coding agent: the branch, Fetch and Sync, the worktrees
  and PRs of your repos, and the clean-up of everything merged, in a small window rather
  than an IDE.
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshot-dark.png">
    <img src="assets/screenshot-light.png" width="640" alt="The window, with an olive green strip on the left: a workspace of four repos and a repo on its own, with their branches, changed files and worktrees">
  </picture>
</p>

## Why

With an agent like Claude Code, Gemini CLI or Codex, code gets written in the terminal: you
describe, the agent writes, you review. The IDE is no longer where you work, and opening it
just to see which branch you are on, get the latest commits or push yours is a lot of
machinery for three clicks.

Ramo is the other half of that pair (the name means "branch" in Italian): a very light git
tool that opens in a fraction of a second and only does what is left to do by hand. See
where each repo stands, change branch, Fetch and Sync. And above all, follow the worktrees
agents create to work in parallel: their state, their PR, one click to test one on your
local environment, then one to prune the worktrees and branches whose PR is merged.

No commit, staging or diff: that is the agent's job (or yours, in the terminal).

## What it does

- **Several sources** in one window, each a git folder or a VS Code workspace.
- **One card per repo**, with a coloured dot for its state: green up to date, amber behind,
  cyan ahead, purple unpublished branch, red error. The repo's name opens its folder, and
  the icon next to it its GitHub page.
- **The branch**, in large type, opens the list of local then remote branches, with a
  filter. Choosing a remote one creates the local branch that follows it.
- **Sync** shows the counts ("Sync ↓2", "Sync ↑1", "Publish") and does what VS Code does:
  `git pull` then `git push`, or `git push -u origin <branch>` to publish. **Fetch** runs
  `git fetch --prune`.
- **Changed files in the way of a Sync** are listed, and overwritten only if you say so; the
  other changed files stay as they are.
- **Fetch all** and **Sync all** do it for every repo at once. Sync all leaves the unpublished
  branches alone.
- **Changed files** unfold under the repo, with their status and the lines added or removed;
  a click opens the file. **Discard changes** puts the repo back to its last commit, and the
  cross on a line does so for that file only, after asking.
- **Worktrees** unfold too: their branch, their state, how long ago they last changed (in
  amber past two weeks) and their PR.
  - **Test here** switches the main checkout to the worktree's branch, to test it where your
    local environment runs; **Give back** puts everything back in place.
  - The bin deletes the worktree after asking, and its branch if you want (ticked from the
    start when the PR is merged).
- **GitHub PRs** of your branches are shown, through `gh`; a click opens them.
- **Clean up** deletes at once, in every repo, the worktrees, the branches, or both, whose PR
  is merged. Each has its box, ticked unless it has uncommitted changes, and the question says
  how much disk space it frees.
- It fetches when it opens, then every 5 minutes; the state is refreshed every 5 seconds.
- In French on a PC in French, in English elsewhere (**Sources** to change), and light or
  dark like the system.

## Download

Take the file for your system from the [Releases](../../releases).

| System | File | Note |
| --- | --- | --- |
| Windows | `ramo-x86_64.exe` | one file, nothing to install; not signed, so Windows warns: **More info**, then **Run anyway** |
| Linux | `ramo-x86_64.AppImage` | make it executable, then open it; it adds itself to the applications menu |
| macOS 11 and later | `ramo-macos.dmg` | not notarized: on first launch, allow it in System Settings, Privacy & Security |

It needs `git`, and [`gh`](https://cli.github.com/), signed in, to show the PRs.

## How to use it

The first time, choose a git folder, or a `.code-workspace` file to follow all its folders.
**Sources**, at the bottom of the strip, adds or removes some. The list, the language and the
size of the window are kept in `ramo/config.json`, in the user's configuration folder.

```bash
ramo-x86_64.AppImage --source ~/projects/team.code-workspace --source ~/projects/toolbox
```

`--source`, as many times as needed, opens these folders or workspaces instead of the saved
ones.

The window moves by the strip or the title line, and a double click there maximizes it. It
resizes by its edges, and opens next time at the size you gave it; a double click on the top
or bottom edge fits its height to the repos.

## Build

Stable Rust (2024 edition).

```bash
cargo run                     # run it
cargo test                    # the tests, which need git

scripts/package.sh            # the package for this system, in dist/
scripts/package.sh linux      # AppImage (needs appimagetool and rsvg-convert)
scripts/package.sh windows    # .exe: on Windows (Git Bash), or from Linux with mingw-w64
                              #   and `rustup target add x86_64-pc-windows-gnu`
scripts/package.sh macos      # universal .dmg, on a Mac only
scripts/package.sh all        # everything this machine can build
scripts/make-icons.sh         # icons again, from assets/ramo.svg
```

The `package` workflow builds the three packages, each on its own system, at each push to
`main`. Pushing a `v*` tag publishes the packages of that commit as a release.

See also [Varco](https://github.com/RpGmAx/varco), temporary SSH access to another PC for
your coding agent.

## Credits

[egui](https://github.com/emilk/egui) for the window. The
[Fira Sans](https://github.com/mozilla/Fira) font is under the SIL Open Font License
([assets/fonts/OFL.txt](assets/fonts/OFL.txt)). Ramo itself is under the
[MIT licence](LICENSE).
