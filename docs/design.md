# Ramo — design

## Why

Opening VS Code only to check or change the branch, fetch and sync a handful of
repos is heavy. This app replaces that use, so VS Code no longer needs to be opened
for it.

## Goals

- For each repo, show the branch, the commits behind and ahead of its
  upstream (↓/↑), and the number of modified files.
- Change the branch, Fetch, and Sync, like VS Code does.
- Show the worktrees of each repo and let one be tested in the main checkout.

## Non-goals

- Committing, staging, and viewing a diff (VS Code stays the tool for that).
- Managing repos other than the ones listed in the workspace file.

## Anti-goals

- Doing something different from what VS Code would do. Every action runs the
  same `git` command, with the user's own git config.
- Hanging on a credentials prompt: `GIT_TERMINAL_PROMPT=0`, and the git error is
  shown as is.

## Approaches considered

1. **Rust + egui (eframe), a single binary** — chosen. Small, quick to write, and
   the window opens in under a second. The rendering isn't KDE-native.
2. Rust + GTK4 — looks more like the system, but in GNOME style under KDE, with
   about twice as much code.
3. A Plasma widget (QML) — always visible, but painful to debug, and outside Rust.

Option 1 was picked. A tray icon came first, then went: the window is the app.

## Design

- **Sources** (added 2026-11-16, several since 2026-12-08): on first launch the window
  asks for a git folder or a `.code-workspace` file (native picker through the XDG
  portal). « Gérer » at the top lists the sources, each with a cross to remove it, and
  adds a folder or a workspace; the list is kept in `~/.config/ramo/config.json`
  (`{"sources": [...]}`; a former `{"source": ...}` is read as one). A folder gives one
  repo (the git root containing it); a workspace gives its `folders[].path` (JSONC,
  relative to the file), in VS Code order. With several sources each gets a section
  titled with the workspace stem or the folder name, its path on the right; a repo
  already shown by an earlier source is left out, and a source that fails to load shows
  its error in its section. The rows stay one list tagged with their source: adding a
  source appends rows without disturbing anything; removing one moves rows, so results
  in flight are dropped and open confirmations close. `--source <path>`, repeatable,
  forces sources without touching the config.
- **Name, launch, icon** (2026-12-08): shown as « Ramo » (app id, crate, binary
  and config folder `ramo`): « branch » in Italian and Portuguese, short and the same in every
  language the app may be shown in. Icon `ramo<hash of the SVG>`: no dash, since icon lookup falls back
  on the part before a dash, and a hash, since KDE caches icons by name and kept showing
  a former design under the same name; earlier icons are only those named `ramo<hex>`,
  so another app's `ramotion` stays. The icon: an olive branch, three leaves and three
  dark olives ringed in cream, on an ochre tile, drawn with few large shapes to stay
  readable at 48 px. No tray icon: the app is its window,
  closing it quits, and the window fetches every repo on opening and every 5 min. Each
  AppImage launch writes `~/.local/share/applications/ramo.desktop` and its
  icons, removes its earlier icons and runs `kbuildsycoca6` when it wrote
  something, since winit ignores window icons on Wayland and KWin reads them from that
  file. Renderer: glow, without accesskit nor the system font scan (first frame ~45 ms
  instead of ~180 ms).
- **Packaging** (2026-11-16): `scripts/package.sh [linux|windows|macos|all]`. Linux: the
  AppImage. Windows: a single `.exe`, no installer, icon and name embedded by `build.rs`
  (winresource), no console window, git spawned with `CREATE_NO_WINDOW` and killed with
  `taskkill /T` on timeout; cross-built from Linux with mingw-w64. macOS: a universal
  `.app` (lipo of arm64 and x86_64) in a `.dmg`, ad-hoc signed, not notarized; Homebrew
  folders are added to `PATH` since Finder launches get a bare one. Only buildable on a
  Mac, hence `.github/workflows/package.yml` running each build on its own system.
  Icons for all three come from `scripts/make-icons.sh`.
- **Worktree age and removal**: a worktree shows « modifié il y a … », the later of
  its last commit and its uncommitted edits, in amber after 14 days. The trash button
  asks for confirmation, says the branch is kept and how many uncommitted files will
  be lost, then runs `git worktree remove` (`--force` when dirty). A lent worktree
  cannot be removed. « Supprimer les mergés (N) » (2026-12-08), above an unfolded list,
  only offers the worktrees whose PR is merged, each with a box: ticked when clean,
  unticked when it has uncommitted changes, since a coding agent may still be working
  there. Their branches go too (one box for all). The removals run one after the other
  with an « n/N » count, after a `git worktree prune` that drops folders deleted by
  hand, and a failure does not stop the next ones.
- **GitHub** (2026-11-16): the repo name opens `origin` on GitHub. `gh pr list --author
  @me --state all` (every 2 min, newest PR per branch) gives PR badges on the current
  branch and on each worktree, clickable. Removing a worktree can also delete its
  branch (`git branch -D`, since squash merges defeat `-d`), ticked by default when
  its PR is merged and flagged in red otherwise. The icon is installed as PNGs in `hicolor/{48,128,256}x…/apps`: KWin and
  plasmashell list icon folders when they start and showed « ? » for an icon in a
  `scalable` folder created afterwards (an absolute `Icon=` path did not help either).
- **Window** (French labels, redesigned 2026-11-16): one lane per
  repo. A 4 px stripe on the left gives the state: sage up to date, amber behind,
  cyan ahead, violet unpublished, red error. The repo name sits small above the branch,
  which is the largest text (Fira Sans Condensed, since branch names are long ticket
  slugs) and opens the branch picker: local branches, then remote branches with no
  local branch (choosing one creates the tracking branch), with a filter field. A
  detail line says what is going on (« 2 commits à récupérer », « 1 fichier modifié »,
  « fetch il y a 2 min », from the mtime of `FETCH_HEAD`). On the right, Fetch is an
  icon button and Sync is the main button: filled with the state colour and carrying
  the counts (« Sync ↓2 », « Sync ↑1 », « Publier »), or a quiet « À jour » when there
  is nothing to do. A single header line shows the source (or « N sources »), « Gérer » and « Tout
  fetch »; there is no refresh button, status refreshes every 5 s and after each
  action. The window height follows its content (2026-12-08): lanes, unfolded lists,
  errors, and an open confirmation, up to the screen height less
  80 px for the title bar and a panel; a manual resize holds until the content
  changes, and a maximized window is left alone. The branch picker does not resize it:
  it opens above or below the branch name, wherever there is more room, and its list
  shrinks to fit; only a window too short for any list (one repo) grows for it. At its
  top right, « Supprimer les mergées (N) » lists the local branches whose PR is merged,
  except the current one and those checked out in a worktree, each with a box, and runs
  `git branch -D` on the ticked ones; the remote branches stay.
- **Nettoyer** (2026-12-08): next to « Tout fetch », a menu offers both cleanups for
  every repo of the source at once, « Worktrees mergés (N) » and « Branches mergées
  (N) », handy on a monorepo with dozens of agent worktrees. Their confirmations are
  the per-repo ones, grouped under each repo name. While the menu is open every
  worktree status is loaded, and the worktree entry waits for them, so that unticked
  uncommitted work is known.
- **Freed space** (2026-12-08): both worktree confirmations say how much disk the removal
  frees (« Libère environ 5,7 Go. »), each folder's size on its line, counting the
  ticked ones. Sizes are allocated blocks, each hard-linked file once, symlinks not
  followed, so they match `du`; four threads measure them in the background, since a
  monorepo worktree with its node_modules takes seconds on a cold disk cache, and the
  total says « au moins » until they are done. Branch deletion frees nothing worth
  showing: its objects stay until git's garbage collection. Fira Sans (OFL) is embedded; dark and light palettes follow the system
  theme. Git errors are shown under the lane.
- **Changed files and worktrees** (added 2026-11-16): « N fichiers modifiés », in the
  detail line, and the « Worktrees N » button, left of Fetch (2026-12-08; it was a small
  link in the detail line, hard to hit), unfold under the lane. The
  file list shows a status letter, the path and `+a −r` (`git diff HEAD --numstat`);
  clicking a file opens it with `xdg-open`. « Supprimer les modifications (N) » heads the
  list and each line shows a cross on hover (2026-12-09, for the files a pull of some back
  ends leaves behind): both open a confirmation with ticked files, then untracked paths go
  through `git clean -fd` and the others through `git restore --source=HEAD --staged
  --worktree` (a rename also restores its source); ignored files are left alone. Each linked worktree (`git worktree list`)
  shows its folder, branch and state (in a bordered box seven rows high that scrolls on
  its own, so dozens of worktrees do not stretch the window), with « Tester ici »: the worktree is detached
  and the main checkout switches to its branch, since the local stack serves the main
  checkout. Uncommitted changes stay in the worktree (said in the button's hover).
  The loan is recorded in the repo's local config (`ramo.borrow.*`: branch,
  worktree, previous branch or commit of the main checkout); « Rendre » puts the main
  checkout back where it was and reattaches the worktree. One loan at a time per repo.
  If the main checkout cannot switch, the worktree is reattached and the error shown.
- **git commands** (same as VS Code):
  - Fetch: `git fetch --prune`.
  - Sync: `git pull`, then `git push`. With no upstream, it publishes the branch:
    `git push -u origin <branch>`.
  - Branch: `git switch <b>` for a local branch, or `git switch --track origin/<b>`
    for a remote one.
## Left to the builder

- The exact layout and the icons.
- The test split: parsers are covered by unit tests, and git actions are tested
  against temporary repos.
