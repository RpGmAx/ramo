use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, Popup, PopupCloseBehavior,
    Rect, RichText, Sense, Stroke, Ui, pos2, vec2,
};
use ramo::git::{self, Borrow, Branches, Change, RepoStatus, Worktree};
use ramo::github::{self, Pr, PrState};
use ramo::labels::{self, Tone};
use ramo::workspace::Repo;
use ramo::{desktop, source};

use crate::theme::{self, Palette};

const REFRESH_EVERY: Duration = Duration::from_secs(5);
const FETCH_EVERY: Duration = Duration::from_secs(5 * 60);
const STRIPE: f32 = 4.0;
const LANE_HEIGHT: f32 = 54.0;
/// Header and one lane.
const MIN_HEIGHT: f32 = 120.0;
/// Room left on the screen for the title bar and a desktop panel.
const SCREEN_RESERVE: f32 = 80.0;

enum Msg {
    Status {
        generation: u64,
        index: usize,
        result: Result<Box<Snapshot>, String>,
    },
    ActionDone {
        generation: u64,
        index: usize,
        result: Result<(), String>,
    },
    Progress {
        generation: u64,
        index: usize,
        done: usize,
        total: usize,
    },
    Picked(Option<PathBuf>),
    Size {
        path: PathBuf,
        bytes: u64,
    },
}

struct Snapshot {
    status: RepoStatus,
    branches: Branches,
    fetched: Option<SystemTime>,
    counts: HashMap<String, (u32, u32)>,
    worktrees: Vec<WorktreeRow>,
    borrow: Option<Borrow>,
    worktrees_checked: bool,
    web: Option<String>,
    // None when not asked this time: the previous list stays.
    prs: Option<HashMap<String, Pr>>,
}

struct WorktreeRow {
    tree: Worktree,
    // Only loaded while the list is unfolded: a status per worktree costs a git call each.
    status: Option<RepoStatus>,
    touched: Option<SystemTime>,
}

struct ConfirmRemove {
    index: usize,
    path: PathBuf,
    branch: Option<String>,
    pr: Option<Pr>,
    dirty: u32,
    delete_branch: bool,
}

impl ConfirmRemove {
    fn new(index: usize, wt: &WorktreeRow, prs: &HashMap<String, Pr>) -> Self {
        let pr = wt.tree.branch.as_ref().and_then(|b| prs.get(b)).cloned();
        Self {
            index,
            path: wt.tree.path.clone(),
            branch: wt.tree.branch.clone(),
            delete_branch: pr.as_ref().is_some_and(|pr| pr.state == PrState::Merged),
            pr,
            dirty: wt.status.as_ref().map_or(0, |s| s.changed),
        }
    }
}

struct CleanItem {
    path: PathBuf,
    branch: String,
    pr: Pr,
    dirty: u32,
    selected: bool,
}

struct BranchItem {
    name: String,
    pr: Pr,
    selected: bool,
}

/// A repo's share of a confirmation, which may span every repo of the source.
struct Group<T> {
    index: usize,
    repo: String,
    items: Vec<T>,
}

struct ConfirmClean {
    groups: Vec<Group<CleanItem>>,
    delete_branches: bool,
}

struct ConfirmBranches {
    groups: Vec<Group<BranchItem>>,
}

struct DiscardItem {
    change: Change,
    selected: bool,
}

struct ConfirmDiscard {
    group: Group<DiscardItem>,
    counts: HashMap<String, (u32, u32)>,
}

fn discard_confirm(index: usize, row: &Row, files: &[Change]) -> ConfirmDiscard {
    ConfirmDiscard {
        group: Group {
            index,
            repo: row.repo.name.clone(),
            items: files
                .iter()
                .map(|change| DiscardItem {
                    change: change.clone(),
                    selected: true,
                })
                .collect(),
        },
        counts: row.counts.clone(),
    }
}

/// Local branches whose PR is merged, except those checked out here or in a worktree,
/// which git refuses to delete.
fn merged_branches(row: &Row, status: &RepoStatus) -> Vec<(String, Pr)> {
    row.branches
        .local
        .iter()
        .filter(|b| status.branch.as_ref() != Some(b))
        .filter(|b| {
            !row.worktrees
                .iter()
                .any(|wt| wt.tree.branch.as_ref() == Some(b))
        })
        .filter_map(|b| {
            let pr = row.prs.get(b).filter(|pr| pr.state == PrState::Merged)?;
            Some((b.clone(), pr.clone()))
        })
        .collect()
}

/// The worktrees whose branch has a merged PR. A lent worktree is detached, so never one.
fn merged_worktrees(row: &Row) -> impl Iterator<Item = (&WorktreeRow, &String, &Pr)> {
    row.worktrees.iter().filter_map(|wt| {
        let branch = wt.tree.branch.as_ref()?;
        let pr = row
            .prs
            .get(branch)
            .filter(|pr| pr.state == PrState::Merged)?;
        Some((wt, branch, pr))
    })
}

fn clean_group(index: usize, row: &Row) -> Option<Group<CleanItem>> {
    let items: Vec<_> = merged_worktrees(row)
        .map(|(wt, branch, pr)| {
            let dirty = wt.status.as_ref().map_or(0, |s| s.changed);
            CleanItem {
                path: wt.tree.path.clone(),
                branch: branch.clone(),
                pr: pr.clone(),
                dirty,
                // Uncommitted work may be a session still running there.
                selected: dirty == 0,
            }
        })
        .collect();
    (!items.is_empty()).then(|| Group {
        index,
        repo: row.repo.name.clone(),
        items,
    })
}

fn branch_group(index: usize, row: &Row) -> Option<Group<BranchItem>> {
    let Some(Ok(status)) = &row.status else {
        return None;
    };
    let items: Vec<_> = merged_branches(row, status)
        .into_iter()
        .map(|(name, pr)| BranchItem {
            name,
            pr,
            selected: true,
        })
        .collect();
    (!items.is_empty()).then(|| Group {
        index,
        repo: row.repo.name.clone(),
        items,
    })
}

impl ConfirmClean {
    fn new(groups: Vec<Group<CleanItem>>) -> Option<Self> {
        (!groups.is_empty()).then_some(Self {
            groups,
            delete_branches: true,
        })
    }

    fn removals(&self, group: &Group<CleanItem>) -> Vec<git::Removal> {
        group
            .items
            .iter()
            .filter(|item| item.selected)
            .map(|item| git::Removal {
                path: item.path.clone(),
                force: item.dirty > 0,
                branch: self.delete_branches.then(|| item.branch.clone()),
            })
            .collect()
    }
}

/// « Libère environ 5,7 Go. », or what is known so far while some folders are measured.
fn freed_label<'a>(
    sizes: &HashMap<PathBuf, Option<u64>>,
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> String {
    let (mut total, mut pending, mut count) = (0, 0, 0);
    for path in paths {
        count += 1;
        match sizes.get(path) {
            Some(Some(bytes)) => total += bytes,
            _ => pending += 1,
        }
    }
    match (count, pending) {
        (0, _) => "Rien à libérer.".to_owned(),
        (_, 0) => format!("Libère environ {}.", labels::size_label(total)),
        (n, p) if p == n => "Calcul de l'espace libéré…".to_owned(),
        _ => format!(
            "Libère au moins {} (calcul en cours…).",
            labels::size_label(total)
        ),
    }
}

/// « … de api ? » for one repo, « … de 3 dépôts ? » for several.
fn scope_title<T>(what: &str, groups: &[Group<T>]) -> String {
    match groups {
        [one] => format!("{what} de {} ?", one.repo),
        many => format!("{what} de {} dépôts ?", many.len()),
    }
}

/// The repo name above each repo's lines, when there are several.
fn grouped_list<T>(
    ui: &mut Ui,
    p: &Palette,
    groups: &mut [Group<T>],
    mut line: impl FnMut(&mut Ui, &mut T),
) {
    let several = groups.len() > 1;
    egui::ScrollArea::vertical()
        .max_height(modal_list_height(ui.ctx()))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for group in groups {
                if several {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(&group.repo)
                            .font(FontId::new(12.0, theme::medium()))
                            .color(p.muted),
                    );
                }
                for item in &mut group.items {
                    line(ui, item);
                }
            }
        });
}

fn toggle_all_link(ui: &mut Ui, mut flags: Vec<&mut bool>) {
    let all = flags.iter().all(|f| **f);
    if ui
        .link(RichText::new(if all { "Tout décocher" } else { "Tout cocher" }).small())
        .clicked()
    {
        for flag in &mut flags {
            **flag = !all;
        }
    }
}

/// A list line: a box, the name (cut to fit when `sub` is absent, a click on it ticks
/// the box), an optional muted `sub` cut to fit, and `details` on the right.
fn check_line(
    ui: &mut Ui,
    p: &Palette,
    selected: &mut bool,
    name: RichText,
    sub: Option<RichText>,
    hover: &str,
    details: impl FnOnce(&mut Ui),
) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    details(&mut row);
    row.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.checkbox(selected, "");
        let mut label = egui::Label::new(name.color(p.text)).sense(Sense::click());
        if sub.is_none() {
            label = label.truncate();
        }
        let clicked = ui.add(label).on_hover_text(hover).clicked();
        if clicked {
            *selected = !*selected;
        }
        if let Some(sub) = sub {
            ui.add_space(10.0);
            ui.add(egui::Label::new(sub.color(p.muted)).truncate())
                .on_hover_text(hover);
        }
    });
}

/// The frame, title, intro and Annuler / Supprimer (n) shared by the confirmations;
/// `body` returns how many lines are ticked. Some(true) to go ahead.
fn confirm_modal(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    intro: &str,
    body: impl FnOnce(&mut Ui) -> usize,
) -> Option<bool> {
    let p = theme::palette(ctx);
    let mut decision = None;
    let modal = egui::Modal::new(egui::Id::unique(id))
        .frame(
            Frame::new()
                .fill(p.raised)
                .stroke(Stroke::new(1.0, p.hairline))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(20)),
        )
        .show(ctx, |ui| {
            ui.set_width(modal_width(ctx));
            ui.label(RichText::new(title).heading().color(p.text));
            ui.add_space(8.0);
            ui.label(RichText::new(intro).color(p.muted));
            ui.add_space(8.0);
            let selected = body(ui);
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let remove = egui::Button::new(
                    RichText::new(format!("Supprimer ({selected})")).color(Color32::WHITE),
                )
                .fill(p.red)
                .stroke(Stroke::NONE)
                .min_size(vec2(124.0, 32.0));
                if ui.add_enabled(selected > 0, remove).clicked() {
                    decision = Some(true);
                }
                if ui
                    .add(egui::Button::new("Annuler").min_size(vec2(96.0, 32.0)))
                    .clicked()
                {
                    decision = Some(false);
                }
            });
        });
    need_height(ctx, modal.response.rect.height() + 40.0);
    if modal.should_close() && decision.is_none() {
        decision = Some(false);
    }
    decision
}

/// gh goes over the network: PRs are reloaded far less often than the status.
const PRS_EVERY: Duration = Duration::from_secs(120);

enum Request {
    Fetch,
    Sync,
    Switch(String),
    Borrow(PathBuf),
    GiveBack,
    AskRemove(ConfirmRemove),
    AskClean(ConfirmClean),
    RemoveWorktrees(Vec<git::Removal>),
    AskDeleteBranches(ConfirmBranches),
    DeleteBranches(Vec<String>),
    AskDiscard(ConfirmDiscard),
    Discard(Vec<Change>),
    Refresh,
}

enum Pick {
    Folder,
    Workspace,
}

struct Source {
    path: PathBuf,
    title: String,
    error: Option<String>,
}

struct Row {
    repo: Repo,
    /// Index into `App::sources`.
    source: usize,
    status: Option<Result<RepoStatus, String>>,
    branches: Branches,
    fetched: Option<SystemTime>,
    counts: HashMap<String, (u32, u32)>,
    worktrees: Vec<WorktreeRow>,
    worktrees_checked: bool,
    borrow: Option<Borrow>,
    show_files: bool,
    show_worktrees: bool,
    web: Option<String>,
    prs: HashMap<String, Pr>,
    prs_asked: Option<Instant>,
    loading: bool,
    busy: bool,
    progress: Option<(usize, usize)>,
    error: Option<String>,
    filter: String,
}

fn new_row(repo: &Repo) -> Row {
    Row {
        repo: repo.clone(),
        source: 0,
        status: None,
        branches: Branches::default(),
        fetched: None,
        counts: HashMap::new(),
        worktrees: Vec::new(),
        worktrees_checked: false,
        borrow: None,
        show_files: false,
        show_worktrees: false,
        web: None,
        prs: HashMap::new(),
        prs_asked: None,
        loading: false,
        busy: false,
        progress: None,
        error: None,
        filter: String::new(),
    }
}

struct App {
    sources: Vec<Source>,
    persist: bool,
    source_error: Option<String>,
    rows: Vec<Row>,
    // Bumped when rows move, so results addressed to their former indexes are dropped.
    generation: u64,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    last_refresh: Option<Instant>,
    picking: bool,
    confirm: Option<ConfirmRemove>,
    confirm_clean: Option<ConfirmClean>,
    confirm_branches: Option<ConfirmBranches>,
    confirm_discard: Option<ConfirmDiscard>,
    last_auto_fetch: Option<Instant>,
    auto_height: bool,
    // While the « Nettoyer » menu is open every worktree status is loaded, to tell which
    // merged worktrees still have uncommitted work.
    want_worktree_status: bool,
    // Worktree folder sizes while a removal is being confirmed; None while measured.
    sizes: HashMap<PathBuf, Option<u64>>,
    // The last height asked of the window: a manual resize holds until the content changes.
    fitted: Option<f32>,
}

pub fn run(overrides: Vec<PathBuf>) -> anyhow::Result<()> {
    let persist = overrides.is_empty();
    let initial = if persist {
        source::load_saved(&source::config_file())
    } else {
        overrides
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!(
                "{} {}",
                desktop::APP_NAME,
                env!("CARGO_PKG_VERSION")
            ))
            .with_app_id(desktop::APP_ID)
            .with_inner_size([760.0, forced_height().unwrap_or(380.0)])
            .with_min_inner_size([560.0, MIN_HEIGHT])
            // Windows, macOS and X11 use it; Wayland takes the desktop file's icon instead.
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icons/ramo-128.rgba").to_vec(),
                width: 128,
                height: 128,
            }),
        ..Default::default()
    };
    eframe::run_native(
        desktop::APP_NAME,
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            #[cfg(debug_assertions)]
            if let Ok(forced) = std::env::var("RAMO_THEME") {
                cc.egui_ctx.set_theme(match forced.as_str() {
                    "light" => egui::Theme::Light,
                    _ => egui::Theme::Dark,
                });
            }
            let (tx, rx) = channel();
            let mut app = App {
                sources: Vec::new(),
                persist,
                source_error: None,
                rows: Vec::new(),
                generation: 0,
                tx,
                rx,
                last_refresh: None,
                picking: false,
                confirm: None,
                confirm_clean: None,
                confirm_branches: None,
                confirm_discard: None,
                last_auto_fetch: None,
                auto_height: forced_height().is_none(),
                want_worktree_status: false,
                sizes: HashMap::new(),
                fitted: None,
            };
            app.load_sources(initial);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Dev aid: `RAMO_HEIGHT` sets the window height and turns its fitting to the content off.
fn forced_height() -> Option<f32> {
    #[cfg(debug_assertions)]
    if let Some(h) = std::env::var("RAMO_HEIGHT")
        .ok()
        .and_then(|h| h.parse().ok())
    {
        return Some(h);
    }
    None
}

fn overlay_id() -> egui::Id {
    egui::Id::unique("overlay-height")
}

/// A confirmation stays inside a narrow window.
fn modal_width(ctx: &egui::Context) -> f32 {
    (ctx.content_rect().width() - 80.0).min(520.0)
}

/// A confirmation's list shrinks before the window has to grow for it.
fn modal_list_height(ctx: &egui::Context) -> f32 {
    (ctx.content_rect().height() - 260.0).clamp(100.0, 300.0)
}

/// A popup or modal asks the window to be at least this tall while it is open.
fn need_height(ctx: &egui::Context, height: f32) {
    ctx.data_mut(|d| {
        let need = d.get_temp_mut_or_default::<f32>(overlay_id());
        *need = need.max(height);
    });
}

impl App {
    /// Rows of repos still listed keep their state. Only when they moved (a source removed)
    /// are in-flight results dropped and open confirmations, which hold row indexes, closed.
    fn load_sources(&mut self, paths: Vec<PathBuf>) {
        let before: Vec<PathBuf> = self.rows.iter().map(|r| r.repo.path.clone()).collect();
        let mut old: HashMap<PathBuf, Row> = self
            .rows
            .drain(..)
            .map(|row| (row.repo.path.clone(), row))
            .collect();
        let mut rows = Vec::new();
        self.sources = source::load_all(&paths)
            .into_iter()
            .enumerate()
            .map(|(index, loaded)| {
                let error = match loaded.repos {
                    Ok(repos) => {
                        for repo in repos {
                            let mut row = old.remove(&repo.path).unwrap_or_else(|| new_row(&repo));
                            (row.repo, row.source) = (repo, index);
                            rows.push(row);
                        }
                        None
                    }
                    Err(e) => Some(e),
                };
                Source {
                    path: loaded.path,
                    title: loaded.title,
                    error,
                }
            })
            .collect();
        let kept_in_place = rows.len() >= before.len()
            && rows
                .iter()
                .zip(&before)
                .all(|(row, path)| &row.repo.path == path);
        if !kept_in_place {
            self.generation += 1;
            for row in &mut rows {
                (row.busy, row.loading, row.progress) = (false, false, None);
            }
            self.confirm = None;
            self.confirm_clean = None;
            self.confirm_branches = None;
            self.confirm_discard = None;
            self.sizes.clear();
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("RAMO_UNFOLD").is_some() {
            for row in &mut rows {
                (row.show_files, row.show_worktrees) = (true, true);
            }
        }
        self.rows = rows;
        self.last_refresh = None;
    }

    fn set_sources(&mut self, paths: Vec<PathBuf>) {
        if self.persist
            && let Err(e) = source::save(&source::config_file(), &paths)
        {
            self.source_error = Some(e.to_string());
            return;
        }
        self.source_error = None;
        self.load_sources(paths);
    }

    fn add_source(&mut self, path: PathBuf) {
        let mut paths: Vec<PathBuf> = self.sources.iter().map(|s| s.path.clone()).collect();
        let shown: Vec<PathBuf> = self.rows.iter().map(|r| r.repo.path.clone()).collect();
        if let Err(e) = source::check_addition(&path, &paths, &shown) {
            self.source_error = Some(format!("{} : {e}", path.display()));
            return;
        }
        paths.push(path);
        self.set_sources(paths);
    }

    fn remove_source(&mut self, index: usize) {
        let paths = self
            .sources
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .map(|(_, s)| s.path.clone())
            .collect();
        self.set_sources(paths);
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        self.last_refresh = Some(Instant::now());
        for (index, row) in self.rows.iter_mut().enumerate() {
            if row.loading || row.busy {
                continue;
            }
            row.loading = true;
            let path = row.repo.path.clone();
            let (with_counts, with_worktrees) = (
                row.show_files,
                row.show_worktrees || self.want_worktree_status,
            );
            let with_prs = row.prs_asked.is_none_or(|t| t.elapsed() >= PRS_EVERY);
            if with_prs {
                row.prs_asked = Some(Instant::now());
            }
            let (tx, ctx, generation) = (self.tx.clone(), ctx.clone(), self.generation);
            std::thread::spawn(move || {
                let result = snapshot(&path, with_counts, with_worktrees, with_prs)
                    .map(Box::new)
                    .map_err(|e| e.to_string());
                let _ = tx.send(Msg::Status {
                    generation,
                    index,
                    result,
                });
                ctx.request_repaint();
            });
        }
    }

    fn start(&mut self, ctx: &egui::Context, index: usize, request: Request) {
        let row = &mut self.rows[index];
        if row.busy {
            return;
        }
        row.busy = true;
        row.error = None;
        let path = row.repo.path.clone();
        let (tx, ctx, generation) = (self.tx.clone(), ctx.clone(), self.generation);
        std::thread::spawn(move || {
            let result = match request {
                Request::Fetch => git::fetch(&path),
                Request::Sync => git::sync(&path),
                Request::Switch(target) => git::switch(&path, &target),
                Request::Borrow(worktree) => git::borrow(&path, &worktree),
                Request::GiveBack => git::give_back(&path),
                Request::RemoveWorktrees(removals) => {
                    let total = removals.len();
                    git::remove_worktrees(&path, &removals, |done| {
                        if total > 1 {
                            let _ = tx.send(Msg::Progress {
                                generation,
                                index,
                                done,
                                total,
                            });
                            ctx.request_repaint();
                        }
                    })
                }
                Request::DeleteBranches(branches) => {
                    let total = branches.len();
                    git::delete_branches(&path, &branches, |done| {
                        if total > 1 {
                            let _ = tx.send(Msg::Progress {
                                generation,
                                index,
                                done,
                                total,
                            });
                            ctx.request_repaint();
                        }
                    })
                }
                Request::Discard(changes) => git::discard(&path, &changes),
                Request::Refresh
                | Request::AskRemove(_)
                | Request::AskClean(_)
                | Request::AskDeleteBranches(_)
                | Request::AskDiscard(_) => Ok(()),
            }
            .map_err(|e| e.to_string());
            let _ = tx.send(Msg::ActionDone {
                generation,
                index,
                result,
            });
            ctx.request_repaint();
        });
    }

    fn pick(&mut self, ctx: &egui::Context, kind: Pick) {
        self.picking = true;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new();
            let picked = match kind {
                Pick::Folder => dialog.set_title("Choisir un dossier git").pick_folder(),
                Pick::Workspace => dialog
                    .set_title("Choisir un fichier workspace")
                    .add_filter("Workspace VS Code", &["code-workspace"])
                    .pick_file(),
            };
            let _ = tx.send(Msg::Picked(picked));
            ctx.request_repaint();
        });
    }

    fn drain(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Status {
                    generation,
                    index,
                    result,
                } if generation == self.generation => {
                    let row = &mut self.rows[index];
                    row.loading = false;
                    match result {
                        Ok(snap) => {
                            row.status = Some(Ok(snap.status));
                            row.branches = snap.branches;
                            row.fetched = snap.fetched;
                            row.counts = snap.counts;
                            row.worktrees = snap.worktrees;
                            row.worktrees_checked = snap.worktrees_checked;
                            // Asked before the « Nettoyer » menu opened: ask again now.
                            if self.want_worktree_status && !snap.worktrees_checked {
                                self.last_refresh = None;
                            }
                            row.borrow = snap.borrow;
                            row.web = snap.web;
                            if let Some(prs) = snap.prs {
                                row.prs = prs;
                            }
                            #[cfg(debug_assertions)]
                            if std::env::var_os("RAMO_ALL_MERGED").is_some() {
                                // Dev aid: every local branch passes for merged, to see the
                                // cleanups with real repos and nothing deleted for real.
                                for (number, branch) in row.branches.local.iter().enumerate() {
                                    row.prs.entry(branch.clone()).or_insert(Pr {
                                        number: number as u32 + 1,
                                        state: PrState::Merged,
                                        url: String::new(),
                                    });
                                }
                            }
                        }
                        Err(e) => row.status = Some(Err(e)),
                    }
                }
                Msg::ActionDone {
                    generation,
                    index,
                    result,
                } if generation == self.generation => {
                    let row = &mut self.rows[index];
                    row.busy = false;
                    row.progress = None;
                    row.error = result.err();
                    self.last_refresh = None;
                }
                Msg::Progress {
                    generation,
                    index,
                    done,
                    total,
                } if generation == self.generation => {
                    self.rows[index].progress = Some((done, total));
                }
                Msg::Size { path, bytes } => {
                    // Dropped when the confirmation closed meanwhile.
                    if let Some(slot) = self.sizes.get_mut(&path) {
                        *slot = Some(bytes);
                    }
                }
                Msg::Picked(picked) => {
                    self.picking = false;
                    if let Some(path) = picked {
                        self.add_source(path);
                    }
                }
                _ => {}
            }
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui.ctx());
        let ctx = ui.ctx().clone();
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() / 2.0 - 110.0).max(24.0));
            ui.label(
                RichText::new(desktop::APP_NAME)
                    .font(FontId::new(30.0, theme::branch()))
                    .color(p.text),
            );
            ui.add_space(6.0);
            ui.set_max_width(420.0);
            ui.label(
                RichText::new(
                    "Choisissez le dépôt git à suivre, ou un fichier .code-workspace pour en suivre plusieurs.",
                )
                .color(p.muted),
            );
            ui.add_space(20.0);
            ui.add_enabled_ui(!self.picking, |ui| {
                let primary = egui::Button::new(
                    RichText::new("Choisir un dossier git").color(p.base),
                )
                .fill(p.link)
                .stroke(Stroke::NONE)
                .min_size(vec2(240.0, 34.0));
                if ui.add(primary).clicked() {
                    self.pick(&ctx, Pick::Folder);
                }
                ui.add_space(4.0);
                let secondary = egui::Button::new("Choisir un fichier workspace")
                    .min_size(vec2(240.0, 34.0));
                if ui.add(secondary).clicked() {
                    self.pick(&ctx, Pick::Workspace);
                }
            });
            if let Some(error) = &self.source_error {
                ui.add_space(12.0);
                ui.colored_label(p.error(), error);
            }
        });
    }

    fn header(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui.ctx());
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.set_min_height(30.0);
            let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            paint_folder(ui, rect, p.muted);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let fetch_all = ui
                    .add_enabled(!self.rows.is_empty(), egui::Button::new("Tout fetch"))
                    .on_hover_text("Récupérer les nouveautés de tous les dépôts");
                if fetch_all.clicked() {
                    for index in 0..self.rows.len() {
                        self.start(&ctx, index, Request::Fetch);
                    }
                }
                let clean = ui
                    .add_enabled(!self.rows.is_empty(), egui::Button::new("Nettoyer"))
                    .on_hover_text(
                        "Supprimer d'un coup, dans tous les dépôts, les worktrees et les branches dont la PR est mergée",
                    );
                #[cfg(debug_assertions)]
                if std::env::var_os("RAMO_MENU").is_some() {
                    Popup::open_id(&ctx, Popup::default_response_id(&clean));
                }
                let open = Popup::menu(&clean)
                    .show(|ui| {
                        ui.set_min_width(240.0);
                        let worktrees: usize =
                            self.rows.iter().map(|r| merged_worktrees(r).count()).sum();
                        let ready = self.clean_all();
                        let pending = worktrees > 0 && ready.is_none();
                        let entry = ui
                            .add_enabled(
                                worktrees > 0 && !pending,
                                egui::Button::new(format!("Worktrees mergés ({worktrees})")),
                            )
                            .on_disabled_hover_text(if pending {
                                "Vérification des fichiers modifiés des worktrees…"
                            } else {
                                "Aucun worktree dont la PR est mergée"
                            });
                        if entry.clicked() {
                            self.confirm_clean = ready.flatten();
                            ui.close();
                        }
                        let prune = self.prune_all();
                        let branches: usize = prune
                            .as_ref()
                            .map_or(0, |c| c.groups.iter().map(|g| g.items.len()).sum());
                        let entry = ui
                            .add_enabled(
                                branches > 0,
                                egui::Button::new(format!("Branches mergées ({branches})")),
                            )
                            .on_disabled_hover_text("Aucune branche locale dont la PR est mergée");
                        if entry.clicked() {
                            self.confirm_branches = prune;
                            ui.close();
                        }
                    })
                    .is_some();
                if open != self.want_worktree_status {
                    self.want_worktree_status = open;
                    if open {
                        self.last_refresh = None;
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.set_max_width(ui.available_width() - 80.0);
                    match self.sources.as_slice() {
                        [only] => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(source_label(&only.path)).color(p.muted),
                                )
                                .truncate(),
                            )
                            .on_hover_text(only.path.display().to_string());
                        }
                        several => {
                            ui.label(
                                RichText::new(format!("{} sources", several.len())).color(p.muted),
                            );
                        }
                    }
                    let manage = ui.add_enabled(!self.picking, egui::Link::new("Gérer"));
                    #[cfg(debug_assertions)]
                    if std::env::var_os("RAMO_SOURCES").is_some() {
                        Popup::open_id(&ctx, Popup::default_response_id(&manage));
                    }
                    Popup::menu(&manage).show(|ui| {
                        ui.set_min_width(260.0);
                        let mut remove = None;
                        for (index, source) in self.sources.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.set_max_width(360.0);
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let cross = icon_button(ui, p, 22.0, paint_cross, p.red)
                                        .on_hover_text("Retirer cette source");
                                    if cross.clicked() {
                                        remove = Some(index);
                                    }
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        ui.add(
                                            egui::Label::new(source_label(&source.path))
                                                .truncate(),
                                        )
                                        .on_hover_text(source.path.display().to_string());
                                    });
                                });
                            });
                        }
                        if let Some(index) = remove {
                            ui.close();
                            self.remove_source(index);
                        }
                        ui.separator();
                        if ui.button("Ajouter un dossier git…").clicked() {
                            ui.close();
                            self.pick(&ctx, Pick::Folder);
                        }
                        if ui.button("Ajouter un workspace…").clicked() {
                            ui.close();
                            self.pick(&ctx, Pick::Workspace);
                        }
                    });
                });
            });
        });
        if let Some(error) = &self.source_error {
            ui.colored_label(p.error(), error);
        }
    }

    /// Measures the folders not measured yet, a few at a time: a monorepo worktree with
    /// its node_modules takes seconds when the disk cache is cold.
    fn measure<'a>(&mut self, ctx: &egui::Context, paths: impl Iterator<Item = &'a PathBuf>) {
        let queue: Vec<PathBuf> = paths
            .filter(|path| !self.sizes.contains_key(*path))
            .cloned()
            .collect();
        if queue.is_empty() {
            return;
        }
        for path in &queue {
            self.sizes.insert(path.clone(), None);
        }
        let workers = queue.len().min(4);
        let queue = std::sync::Arc::new(std::sync::Mutex::new(queue));
        for _ in 0..workers {
            let (queue, tx, ctx) = (queue.clone(), self.tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                while let Some(path) = queue.lock().ok().and_then(|mut q| q.pop()) {
                    let bytes = ramo::disk::folder_size(&path);
                    let _ = tx.send(Msg::Size { path, bytes });
                    ctx.request_repaint();
                }
            });
        }
    }

    fn confirm_remove(&mut self, ctx: &egui::Context) {
        if let Some(confirm) = &self.confirm {
            let path = confirm.path.clone();
            self.measure(ctx, std::iter::once(&path));
        }
        let sizes = &self.sizes;
        let Some(confirm) = &mut self.confirm else {
            return;
        };
        let p = theme::palette(ctx);
        let mut decision = None;
        let modal = egui::Modal::new(egui::Id::unique("remove-worktree"))
            .frame(
                Frame::new()
                    .fill(p.raised)
                    .stroke(Stroke::new(1.0, p.hairline))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.label(
                    RichText::new(format!(
                        "Supprimer le worktree {} ?",
                        folder_name(&confirm.path)
                    ))
                    .heading()
                    .color(p.text),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "Le dossier {} sera supprimé.",
                        source_label(&confirm.path)
                    ))
                    .color(p.muted),
                );
                ui.add_space(4.0);
                ui.label(RichText::new(freed_label(sizes, [&confirm.path])).color(p.text));
                if let Some(branch) = &confirm.branch {
                    ui.add_space(8.0);
                    ui.checkbox(
                        &mut confirm.delete_branch,
                        RichText::new(format!("Supprimer aussi la branche {branch}")).color(p.text),
                    );
                    let note = match (&confirm.pr, confirm.delete_branch) {
                        (Some(pr), _) if pr.state == PrState::Merged => Some((
                            format!("{} : son travail est dans master.", github::pr_label(pr)),
                            p.muted,
                        )),
                        (pr, true) => Some((
                            format!(
                                "{} : les commits que personne n'a récupérés seront perdus.",
                                pr.as_ref().map_or("Pas de PR".to_owned(), github::pr_label)
                            ),
                            p.red,
                        )),
                        _ => None,
                    };
                    if let Some((text, color)) = note {
                        ui.label(RichText::new(text).small().color(color));
                    }
                }
                if confirm.dirty > 0 {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "Ses {} seront perdus.",
                            labels::files_label(confirm.dirty)
                        ))
                        .color(p.red),
                    );
                }
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let remove =
                        egui::Button::new(RichText::new("Supprimer").color(Color32::WHITE))
                            .fill(p.red)
                            .stroke(Stroke::NONE)
                            .min_size(vec2(104.0, 32.0));
                    if ui.add(remove).clicked() {
                        decision = Some(true);
                    }
                    if ui
                        .add(egui::Button::new("Annuler").min_size(vec2(96.0, 32.0)))
                        .clicked()
                    {
                        decision = Some(false);
                    }
                });
            });
        need_height(ctx, modal.response.rect.height() + 40.0);
        if modal.should_close() && decision.is_none() {
            decision = Some(false);
        }
        if let Some(remove) = decision {
            let confirm = self.confirm.take().expect("checked above");
            if remove {
                self.start(
                    ctx,
                    confirm.index,
                    Request::RemoveWorktrees(vec![git::Removal {
                        path: confirm.path,
                        force: confirm.dirty > 0,
                        branch: confirm.branch.filter(|_| confirm.delete_branch),
                    }]),
                );
            }
        }
    }

    fn confirm_clean(&mut self, ctx: &egui::Context) {
        if let Some(confirm) = &self.confirm_clean {
            let paths: Vec<_> = confirm
                .groups
                .iter()
                .flat_map(|g| g.items.iter().map(|i| i.path.clone()))
                .collect();
            self.measure(ctx, paths.iter());
        }
        let sizes = &self.sizes;
        let Some(confirm) = &mut self.confirm_clean else {
            return;
        };
        let title = scope_title("Supprimer les worktrees mergés", &confirm.groups);
        let decision = confirm_modal(
            ctx,
            "clean-worktrees",
            &title,
            "Leur PR est mergée, leur travail est dans master. Les dossiers cochés seront supprimés.",
            |ui| {
                let p = theme::palette(ui.ctx());
                toggle_all_link(
                    ui,
                    confirm
                        .groups
                        .iter_mut()
                        .flat_map(|g| g.items.iter_mut().map(|i| &mut i.selected))
                        .collect(),
                );
                ui.add_space(4.0);
                grouped_list(ui, p, &mut confirm.groups, |ui, item| {
                    check_line(
                        ui,
                        p,
                        &mut item.selected,
                        RichText::new(folder_name(&item.path))
                            .font(FontId::new(13.0, theme::medium())),
                        Some(RichText::new(&item.branch).font(FontId::new(13.0, theme::branch()))),
                        &item.path.display().to_string(),
                        |ui| {
                            ui.label(
                                RichText::new(match sizes.get(&item.path) {
                                    Some(Some(bytes)) => labels::size_label(*bytes),
                                    _ => "…".to_owned(),
                                })
                                .small()
                                .color(p.muted),
                            );
                            if item.dirty > 0 {
                                ui.label(
                                    RichText::new(labels::files_label(item.dirty))
                                        .small()
                                        .color(p.red),
                                );
                            }
                            pr_badge(ui, p, &item.pr);
                        },
                    );
                });
                ui.add_space(8.0);
                ui.checkbox(
                    &mut confirm.delete_branches,
                    RichText::new("Supprimer aussi leurs branches").color(p.text),
                );
                let items = || confirm.groups.iter().flat_map(|g| &g.items);
                ui.add_space(4.0);
                ui.label(
                    RichText::new(freed_label(
                        sizes,
                        items().filter(|item| item.selected).map(|item| &item.path),
                    ))
                    .color(p.text),
                );
                let dirty = items()
                    .filter(|item| item.selected && item.dirty > 0)
                    .count() as u32;
                if dirty > 0 {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "{} avec des fichiers modifiés : ces modifications seront perdues.",
                            labels::worktrees_label(dirty)
                        ))
                        .color(p.red),
                    );
                }
                items().filter(|item| item.selected).count()
            },
        );
        if let Some(remove) = decision {
            let confirm = self.confirm_clean.take().expect("checked above");
            if remove {
                for group in &confirm.groups {
                    let removals = confirm.removals(group);
                    if !removals.is_empty() {
                        self.start(ctx, group.index, Request::RemoveWorktrees(removals));
                    }
                }
            }
        }
    }

    fn confirm_branches(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &mut self.confirm_branches else {
            return;
        };
        let title = scope_title("Supprimer les branches mergées", &confirm.groups);
        let decision = confirm_modal(
            ctx,
            "delete-branches",
            &title,
            "Leur PR est mergée, leur travail est dans master. Les branches cochées seront supprimées en local ; celles du dépôt distant ne bougent pas.",
            |ui| {
                let p = theme::palette(ui.ctx());
                toggle_all_link(
                    ui,
                    confirm
                        .groups
                        .iter_mut()
                        .flat_map(|g| g.items.iter_mut().map(|i| &mut i.selected))
                        .collect(),
                );
                ui.add_space(4.0);
                grouped_list(ui, p, &mut confirm.groups, |ui, item| {
                    check_line(
                        ui,
                        p,
                        &mut item.selected,
                        RichText::new(&item.name).font(FontId::new(13.0, theme::branch())),
                        None,
                        &item.name,
                        |ui| pr_badge(ui, p, &item.pr),
                    );
                });
                confirm
                    .groups
                    .iter()
                    .flat_map(|g| &g.items)
                    .filter(|item| item.selected)
                    .count()
            },
        );
        if let Some(remove) = decision {
            let confirm = self.confirm_branches.take().expect("checked above");
            if remove {
                for group in confirm.groups {
                    let branches: Vec<_> = group
                        .items
                        .into_iter()
                        .filter(|item| item.selected)
                        .map(|item| item.name)
                        .collect();
                    if !branches.is_empty() {
                        self.start(ctx, group.index, Request::DeleteBranches(branches));
                    }
                }
            }
        }
    }

    fn confirm_discard(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &mut self.confirm_discard else {
            return;
        };
        let title = scope_title(
            "Supprimer les modifications",
            std::slice::from_ref(&confirm.group),
        );
        let decision = confirm_modal(
            ctx,
            "discard",
            &title,
            "Les fichiers modifiés reviennent à leur version du dernier commit, les nouveaux fichiers sont supprimés. Les fichiers ignorés par git ne bougent pas.",
            |ui| {
                let p = theme::palette(ui.ctx());
                if confirm.group.items.len() > 1 {
                    toggle_all_link(
                        ui,
                        confirm
                            .group
                            .items
                            .iter_mut()
                            .map(|i| &mut i.selected)
                            .collect(),
                    );
                    ui.add_space(4.0);
                }
                let counts = &confirm.counts;
                grouped_list(
                    ui,
                    p,
                    std::slice::from_mut(&mut confirm.group),
                    |ui, item| {
                        let (_, word) = labels::change_label(item.change.kind);
                        let (added, removed) =
                            counts.get(&item.change.path).copied().unwrap_or_default();
                        check_line(
                            ui,
                            p,
                            &mut item.selected,
                            RichText::new(&item.change.path),
                            None,
                            &format!("{}, {word}", item.change.path),
                            |ui| {
                                if removed > 0 {
                                    ui.label(
                                        RichText::new(format!("−{removed}")).small().color(p.red),
                                    );
                                }
                                if added > 0 {
                                    ui.label(
                                        RichText::new(format!("+{added}")).small().color(p.sage),
                                    );
                                }
                                ui.label(RichText::new(word).small().color(p.muted));
                            },
                        );
                    },
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Irréversible : ce qui n'est pas commité sera perdu.")
                        .color(p.red),
                );
                confirm.group.items.iter().filter(|i| i.selected).count()
            },
        );
        if let Some(discard) = decision {
            let confirm = self.confirm_discard.take().expect("checked above");
            let changes: Vec<_> = confirm
                .group
                .items
                .into_iter()
                .filter(|item| item.selected)
                .map(|item| item.change)
                .collect();
            if discard && !changes.is_empty() {
                self.start(ctx, confirm.group.index, Request::Discard(changes));
            }
        }
    }

    /// None while some worktree statuses are still loading.
    fn clean_all(&self) -> Option<Option<ConfirmClean>> {
        let pending = self
            .rows
            .iter()
            .any(|r| !r.worktrees_checked && merged_worktrees(r).next().is_some());
        (!pending).then(|| {
            ConfirmClean::new(
                self.rows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, r)| clean_group(i, r))
                    .collect(),
            )
        })
    }

    fn prune_all(&self) -> Option<ConfirmBranches> {
        let groups: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| branch_group(i, r))
            .collect();
        (!groups.is_empty()).then_some(ConfirmBranches { groups })
    }

    fn fit_height(&mut self, ctx: &egui::Context, content: f32) {
        if !self.auto_height {
            return;
        }
        let (monitor, maximized) = ctx.input(|i| {
            let v = i.viewport();
            (
                v.monitor_size,
                v.maximized.unwrap_or(false) || v.fullscreen.unwrap_or(false),
            )
        });
        if maximized {
            return;
        }
        let need = content.max(ctx.data(|d| d.get_temp::<f32>(overlay_id()).unwrap_or(0.0)));
        let max = monitor.map_or(f32::INFINITY, |m| m.y - SCREEN_RESERVE);
        let height = need.min(max).max(MIN_HEIGHT).ceil();
        if self.fitted == Some(height) {
            return;
        }
        self.fitted = Some(height);
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(
            ctx.viewport_rect().width(),
            height,
        )));
    }

    /// Returns the height of all the lanes, scrolled or not.
    fn lanes(&mut self, ui: &mut Ui) -> f32 {
        let mut requests = Vec::new();
        let shown = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let titled = self.sources.len() > 1;
                let mut next = 0;
                for (index, row) in self.rows.iter_mut().enumerate() {
                    while next <= row.source {
                        section_head(ui, &self.sources[next], titled);
                        next += 1;
                    }
                    lane(ui, index, row, &mut requests);
                }
                for source in &self.sources[next.min(self.sources.len())..] {
                    section_head(ui, source, titled);
                }
            });
        for (index, request) in requests {
            match request {
                Request::Refresh => self.last_refresh = None,
                Request::AskRemove(confirm) => self.confirm = Some(confirm),
                Request::AskClean(confirm) => self.confirm_clean = Some(confirm),
                Request::AskDeleteBranches(confirm) => self.confirm_branches = Some(confirm),
                Request::AskDiscard(confirm) => self.confirm_discard = Some(confirm),
                request => self.start(ui.ctx(), index, request),
            }
        }
        shown.content_size.y
    }
}

fn lane(ui: &mut Ui, index: usize, row: &mut Row, requests: &mut Vec<(usize, Request)>) {
    let p = theme::palette(ui.ctx());
    let tone = row.status.as_ref().map(labels::tone);
    let stripe = tone.map_or(p.hairline, |t| p.tone(t));
    let shown = Frame::new()
        .fill(p.lane)
        .inner_margin(Margin {
            left: 20,
            right: 14,
            top: 8,
            bottom: 8,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), LANE_HEIGHT),
                Layout::right_to_left(Align::Center),
                |ui| {
                    if let Some(Ok(status)) = &row.status {
                        ui.add_enabled_ui(!row.busy, |ui| {
                            if status.branch.is_some()
                                && sync_button(ui, p, status, tone.unwrap_or(Tone::Clean)).clicked()
                            {
                                requests.push((index, Request::Sync));
                            }
                            if fetch_button(ui, p).clicked() {
                                requests.push((index, Request::Fetch));
                            }
                        });
                        if !row.worktrees.is_empty()
                            && worktrees_button(ui, p, row.worktrees.len(), row.show_worktrees)
                                .clicked()
                        {
                            row.show_worktrees = !row.show_worktrees;
                            requests.push((index, Request::Refresh));
                        }
                        if row.busy {
                            ui.spinner();
                            if let Some((done, total)) = row.progress {
                                ui.label(
                                    RichText::new(format!("{done}/{total}"))
                                        .small()
                                        .color(p.muted),
                                );
                            }
                        }
                    }
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.spacing_mut().interact_size.y = 0.0;
                        repo_name(ui, p, &row.repo.name, row.web.as_deref());
                        match &row.status {
                            None => {
                                ui.label(RichText::new("…").heading().color(p.muted));
                            }
                            Some(Err(e)) => {
                                ui.label(
                                    RichText::new("Statut indisponible").heading().color(p.text),
                                );
                                ui.add(
                                    egui::Label::new(RichText::new(e).small().color(p.error()))
                                        .truncate(),
                                );
                            }
                            Some(Ok(status)) => {
                                let merged = branch_group(index, row);
                                ui.add_enabled_ui(!row.busy, |ui| {
                                    branch_picker(
                                        ui,
                                        p,
                                        index,
                                        status,
                                        &row.branches,
                                        merged,
                                        &mut row.filter,
                                        requests,
                                    );
                                });
                                let status = status.clone();
                                detail_line(ui, p, index, &status, row, requests);
                            }
                        }
                    });
                },
            );
            // Still unfolded once its last change is discarded: no empty list.
            if row.show_files
                && let Some(Ok(status)) = &row.status
                && !status.files.is_empty()
            {
                file_list(ui, p, index, row, &status.files, requests);
            }
            // Still unfolded once its last worktree is gone: no empty frame.
            if row.show_worktrees && !row.worktrees.is_empty() {
                worktree_list(ui, p, index, row, requests);
            }
            if let Some(error) = &row.error {
                ui.add_space(6.0);
                let text: String = error.lines().take(6).collect::<Vec<_>>().join("\n");
                ui.add(egui::Label::new(RichText::new(text).small().color(p.error())).wrap());
            }
        });
    let rect = shown.response.rect;
    let painter = ui.painter();
    painter.rect_filled(
        Rect::from_min_size(rect.min, vec2(STRIPE, rect.height())),
        CornerRadius::ZERO,
        stripe,
    );
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.hairline),
    );
}

fn sync_button(ui: &mut Ui, p: &Palette, status: &RepoStatus, tone: Tone) -> egui::Response {
    let label = labels::sync_label(status);
    let button = match p.on_tone(tone) {
        Some(on) => egui::Button::new(RichText::new(label).color(on))
            .fill(p.tone(tone))
            .stroke(Stroke::NONE),
        None => egui::Button::new(RichText::new(label).color(p.muted)),
    };
    ui.add(button.min_size(vec2(104.0, 32.0)))
        .on_hover_text(match tone {
            Tone::Unpublished => "Publier la branche sur origin",
            _ => "Récupérer puis envoyer les commits (git pull, git push)",
        })
}

fn fetch_button(ui: &mut Ui, p: &Palette) -> egui::Response {
    icon_button(ui, p, 32.0, paint_fetch, p.text)
        .on_hover_text("Fetch : récupérer les nouveautés sans toucher à la branche")
}

fn worktrees_button(ui: &mut Ui, p: &Palette, count: usize, open: bool) -> egui::Response {
    let color = if open { p.link } else { p.text };
    // Room on the left for the fork glyph.
    let mut button =
        egui::Button::new(RichText::new(format!("      Worktrees {count}")).color(color))
            .min_size(vec2(0.0, 32.0));
    if open {
        button = button.stroke(Stroke::new(1.0, p.link));
    }
    let response = ui.add(button).on_hover_text(if open {
        "Masquer les worktrees"
    } else {
        "Afficher les worktrees"
    });
    let glyph = Rect::from_center_size(
        pos2(response.rect.left() + 17.0, response.rect.center().y),
        vec2(12.0, 14.0),
    );
    paint_fork(ui, glyph, color);
    response
}

fn icon_button(
    ui: &mut Ui,
    p: &Palette,
    side: f32,
    paint: fn(&Ui, Rect, Color32),
    hover_color: Color32,
) -> egui::Response {
    let response = ui.add(egui::Button::new("").min_size(vec2(side, side)));
    let color = if response.hovered() {
        hover_color
    } else {
        p.muted
    };
    paint(ui, response.rect.shrink(side * 0.28), color);
    response
}

fn paint_trash(ui: &Ui, rect: Rect, color: Color32) {
    let painter = ui.painter();
    let stroke = Stroke::new(1.4, color);
    let lid = rect.top() + rect.height() * 0.2;
    painter.line_segment([pos2(rect.left(), lid), pos2(rect.right(), lid)], stroke);
    let handle = rect.width() * 0.2;
    painter.line(
        vec![
            pos2(rect.center().x - handle, lid),
            pos2(rect.center().x - handle, rect.top()),
            pos2(rect.center().x + handle, rect.top()),
            pos2(rect.center().x + handle, lid),
        ],
        stroke,
    );
    let inset = rect.width() * 0.15;
    painter.line(
        vec![
            pos2(rect.left() + inset, lid),
            pos2(rect.left() + inset * 1.5, rect.bottom()),
            pos2(rect.right() - inset * 1.5, rect.bottom()),
            pos2(rect.right() - inset, lid),
        ],
        stroke,
    );
}

fn detail_line(
    ui: &mut Ui,
    p: &Palette,
    index: usize,
    status: &RepoStatus,
    row: &mut Row,
    requests: &mut Vec<(usize, Request)>,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        for part in labels::details(status) {
            ui.label(RichText::new(part).small().color(p.text));
        }
        if status.changed > 0
            && disclosure(ui, &labels::files_label(status.changed), p.dirty, &mut row.show_files)
        {
            requests.push((index, Request::Refresh));
        }
        if let Some(pr) = status.branch.as_ref().and_then(|b| row.prs.get(b)) {
            pr_badge(ui, p, pr);
        }
        if let Some(borrow) = &row.borrow {
            let name = folder_name(&borrow.worktree);
            let give_back = ui
                .add_enabled(
                    !row.busy,
                    egui::Link::new(RichText::new(format!("Rendre à {name}")).small()),
                )
                .on_hover_text(format!(
                    "{} vient du worktree {name} : remettre le checkout principal sur sa branche d'avant et rendre la branche au worktree",
                    borrow.branch
                ));
            if give_back.clicked() {
                requests.push((index, Request::GiveBack));
            }
        }
        if let Some(elapsed) = row.fetched.and_then(|t| t.elapsed().ok()) {
            ui.label(
                RichText::new(labels::fetched_ago(elapsed))
                    .small()
                    .color(p.muted),
            );
        }
    });
}

/// A clickable label with a chevron that folds and unfolds a section; true when toggled.
fn disclosure(ui: &mut Ui, text: &str, color: Color32, open: &mut bool) -> bool {
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::TextStyle::Small.resolve(ui.style()),
        color,
    );
    let size = vec2(galley.size().x + 14.0, galley.size().y);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    ui.painter().galley(rect.min, galley, color);
    let chevron =
        Rect::from_center_size(pos2(rect.right() - 5.0, rect.center().y), vec2(10.0, 10.0));
    paint_chevron_scaled(ui, chevron, color, *open, 3.0);
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        *open = !*open;
    }
    response.clicked()
}

const FILES_SHOWN: usize = 60;
/// Seven worktree rows: a repo with dozens of worktrees no longer stretches the window.
const WORKTREE_LIST_HEIGHT: f32 = 7.0 * 34.0;

fn file_list(
    ui: &mut Ui,
    p: &Palette,
    index: usize,
    row: &Row,
    files: &[Change],
    requests: &mut Vec<(usize, Request)>,
) {
    let (repo, counts) = (&row.repo.path, &row.counts);
    ui.add_space(4.0);
    let bar = vec2(ui.available_width(), 24.0);
    ui.allocate_ui_with_layout(bar, Layout::right_to_left(Align::Center), |ui| {
        // Room for the glyph painted over the leading spaces.
        let label = format!("     Supprimer les modifications ({})", files.len());
        let button = ui
            .add_enabled(
                !row.busy,
                egui::Button::new(RichText::new(label).small().color(p.red)),
            )
            .on_hover_text("Revenir au dernier commit : fichiers modifiés restaurés, nouveaux fichiers supprimés");
        let glyph = Rect::from_center_size(
            pos2(button.rect.left() + 13.0, button.rect.center().y),
            vec2(10.0, 11.0),
        );
        paint_trash(ui, glyph, p.red);
        if button.clicked() {
            requests.push((index, Request::AskDiscard(discard_confirm(index, row, files))));
        }
    });
    ui.add_space(2.0);
    ui.spacing_mut().item_spacing.y = 0.0;
    for change in files.iter().take(FILES_SHOWN) {
        let (letter, word) = labels::change_label(change.kind);
        let letter_color = match change.kind {
            git::ChangeKind::Modified => p.amber,
            git::ChangeKind::Added => p.sage,
            git::ChangeKind::Deleted | git::ChangeKind::Conflicted => p.red,
            git::ChangeKind::Renamed => p.cyan,
            git::ChangeKind::Untracked => p.violet,
        };
        let deleted = change.kind == git::ChangeKind::Deleted;
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
        // The pointer, not the response: over the cross, the line itself is not hovered.
        let pointed = ui.rect_contains_pointer(rect);
        if pointed && !deleted {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(4), p.raised);
        }
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(vec2(6.0, 0.0)))
                .layout(Layout::right_to_left(Align::Center)),
        );
        if pointed && !row.busy {
            let cross = icon_button(&mut child, p, 18.0, paint_cross, p.red)
                .on_hover_text("Supprimer cette modification");
            if cross.clicked() {
                requests.push((
                    index,
                    Request::AskDiscard(discard_confirm(index, row, std::slice::from_ref(change))),
                ));
            }
        }
        let (added, removed) = counts.get(&change.path).copied().unwrap_or_default();
        if removed > 0 {
            child.label(RichText::new(format!("−{removed}")).small().color(p.red));
        }
        if added > 0 {
            child.label(RichText::new(format!("+{added}")).small().color(p.sage));
        }
        child.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.add_sized(
                [12.0, 18.0],
                egui::Label::new(
                    RichText::new(letter)
                        .font(FontId::new(12.0, theme::medium()))
                        .color(letter_color),
                ),
            );
            let (dir, name) = match change.path.rsplit_once('/') {
                Some((dir, name)) => (format!("{dir}/"), name),
                None => (String::new(), change.path.as_str()),
            };
            let mut job = egui::text::LayoutJob::default();
            let font = FontId::new(13.0, egui::FontFamily::Proportional);
            job.append(&dir, 0.0, egui::TextFormat::simple(font.clone(), p.muted));
            job.append(name, 0.0, egui::TextFormat::simple(font, p.text));
            ui.add(egui::Label::new(job).truncate().selectable(false));
        });
        let response = response.on_hover_text(if deleted {
            format!("{}, {word}", change.path)
        } else {
            format!("{}, {word} : cliquer pour l'ouvrir", change.path)
        });
        if response.clicked() && !deleted {
            open_path(&repo.join(&change.path));
        }
    }
    if files.len() > FILES_SHOWN {
        ui.label(
            RichText::new(format!("et {} autres", files.len() - FILES_SHOWN))
                .small()
                .color(p.muted),
        );
    }
}

fn worktree_list(
    ui: &mut Ui,
    p: &Palette,
    index: usize,
    row: &Row,
    requests: &mut Vec<(usize, Request)>,
) {
    ui.add_space(4.0);
    ui.spacing_mut().item_spacing.y = 0.0;
    let merged = merged_worktrees(row).count();
    if merged > 0 {
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 32.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                let clean = ui
                    .add_enabled(
                        !row.busy && row.worktrees_checked,
                        egui::Button::new(format!("Supprimer les mergés ({merged})"))
                            .min_size(vec2(96.0, 26.0)),
                    )
                    .on_hover_text("Supprimer d'un coup les worktrees dont la PR est mergée");
                if clean.clicked()
                    && let Some(confirm) =
                        ConfirmClean::new(clean_group(index, row).into_iter().collect())
                {
                    requests.push((index, Request::AskClean(confirm)));
                }
            },
        );
    }
    Frame::new()
        .stroke(Stroke::new(1.0, p.hairline))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 0))
        .show(ui, |ui| {
            // The bar takes its own room instead of floating over the trash buttons.
            ui.style_mut().spacing.scroll = egui::style::ScrollStyle::solid();
            egui::ScrollArea::vertical()
                .id_salt(("worktrees", index))
                .max_height(WORKTREE_LIST_HEIGHT)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (i, wt) in row.worktrees.iter().enumerate() {
                        worktree_row(ui, p, index, row, wt, i == 0, requests);
                    }
                });
        });
}

fn worktree_row(
    ui: &mut Ui,
    p: &Palette,
    index: usize,
    row: &Row,
    wt: &WorktreeRow,
    first: bool,
    requests: &mut Vec<(usize, Request)>,
) {
    let lent = row.borrow.as_ref().filter(|b| b.worktree == wt.tree.path);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    if !first {
        ui.painter().hline(
            rect.x_range(),
            rect.top() + 0.5,
            Stroke::new(1.0, p.hairline),
        );
    }
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    child.add_enabled_ui(!row.busy, |ui| {
        if lent.is_none() {
            let remove = icon_button(ui, p, 26.0, paint_trash, p.red)
                .on_hover_text("Supprimer ce worktree");
            if remove.clicked() {
                requests.push((
                    index,
                    Request::AskRemove(ConfirmRemove::new(index, wt, &row.prs)),
                ));
            }
        }
        if lent.is_some() {
            let give_back = ui
                .add(egui::Button::new("Rendre").min_size(vec2(96.0, 26.0)))
                .on_hover_text("Remettre le checkout principal sur sa branche d'avant et rendre la branche au worktree");
            if give_back.clicked() {
                requests.push((index, Request::GiveBack));
            }
        } else if wt.tree.branch.is_some() {
            let dirty = wt.status.as_ref().map_or(0, |s| s.changed);
            let hover = match (&row.borrow, dirty) {
                (Some(other), _) => format!("Rendez d'abord {} à son worktree", other.branch),
                (None, 0) => "Passer le checkout principal sur cette branche, pour la tester sur la stack locale".to_owned(),
                (None, n) => format!(
                    "Passer le checkout principal sur cette branche. Les {} du worktree restent dans le worktree.",
                    labels::files_label(n)
                ),
            };
            let test_here = ui
                .add_enabled(
                    row.borrow.is_none(),
                    egui::Button::new("Tester ici").min_size(vec2(96.0, 26.0)),
                )
                .on_hover_text(&hover)
                .on_disabled_hover_text(&hover);
            if test_here.clicked() {
                requests.push((index, Request::Borrow(wt.tree.path.clone())));
            }
        }
    });
    let branch = wt.tree.branch.as_ref().or(lent.map(|loan| &loan.branch));
    if let Some(pr) = branch.and_then(|b| row.prs.get(b)) {
        pr_badge(&mut child, p, pr);
    }
    if let Some(elapsed) = wt.touched.and_then(|t| t.elapsed().ok()) {
        let color = if labels::is_stale(elapsed) {
            p.amber
        } else {
            p.muted
        };
        child.label(
            RichText::new(labels::touched_ago(elapsed))
                .small()
                .color(color),
        );
    }
    if let Some(status) = &wt.status {
        for part in labels::details(status).into_iter().rev() {
            child.label(RichText::new(part).small().color(p.muted));
        }
        if status.changed > 0 {
            child.label(
                RichText::new(labels::files_label(status.changed))
                    .small()
                    .color(p.dirty),
            );
        }
    }
    if lent.is_some() {
        child.label(
            RichText::new("dans le checkout principal")
                .small()
                .color(p.cyan),
        );
    }
    child.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.label(
            RichText::new(folder_name(&wt.tree.path))
                .font(FontId::new(13.0, theme::medium()))
                .color(p.text),
        );
        let branch = match (&wt.tree.branch, lent) {
            (Some(branch), _) => branch.clone(),
            (None, Some(loan)) => loan.branch.clone(),
            (None, None) => "(HEAD détachée)".to_owned(),
        };
        ui.add(
            egui::Label::new(
                RichText::new(&branch)
                    .font(FontId::new(14.0, theme::branch()))
                    .color(p.muted),
            )
            .truncate(),
        )
        .on_hover_text(wt.tree.path.display().to_string());
    });
}

fn snapshot(
    path: &Path,
    with_counts: bool,
    with_worktrees: bool,
    with_prs: bool,
) -> anyhow::Result<Snapshot> {
    let status = git::status(path)?;
    let counts = if with_counts && status.changed > 0 {
        git::line_counts(path).unwrap_or_default()
    } else {
        HashMap::new()
    };
    let worktrees = git::worktrees(path)
        .unwrap_or_default()
        .into_iter()
        .map(|tree| {
            let status = with_worktrees
                .then(|| git::status(&tree.path).ok())
                .flatten();
            let touched = status
                .as_ref()
                .and_then(|s| git::last_activity(&tree.path, &s.files));
            WorktreeRow {
                tree,
                status,
                touched,
            }
        })
        .collect();
    Ok(Snapshot {
        branches: git::branches(path)?,
        fetched: git::last_fetch(path),
        borrow: git::borrowed(path).unwrap_or(None),
        worktrees_checked: with_worktrees,
        web: git::remote_url(path).and_then(|url| github::web_url(&url)),
        prs: with_prs.then(|| github::prs(path).unwrap_or_default()),
        status,
        counts,
        worktrees,
    })
}

/// A source's title, with several sources, and its loading error.
fn section_head(ui: &mut Ui, source: &Source, titled: bool) {
    if !titled && source.error.is_none() {
        return;
    }
    let p = theme::palette(ui.ctx());
    Frame::new()
        .fill(p.base)
        .inner_margin(Margin {
            left: 20,
            right: 14,
            top: 12,
            bottom: 6,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if titled {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(source.title.to_uppercase())
                            .font(FontId::new(11.0, theme::medium()))
                            .color(p.muted),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(source_label(&source.path))
                                    .small()
                                    .color(p.muted),
                            )
                            .truncate(),
                        )
                        .on_hover_text(source.path.display().to_string());
                    });
                });
            }
            if let Some(error) = &source.error {
                ui.add(egui::Label::new(RichText::new(error).small().color(p.error())).wrap());
            }
        });
}

fn repo_name(ui: &mut Ui, p: &Palette, name: &str, web: Option<&str>) {
    let font = FontId::new(12.0, theme::medium());
    let Some(url) = web else {
        ui.add(egui::Label::new(RichText::new(name).font(font).color(p.muted)).truncate());
        return;
    };
    let id = ui.next_auto_id();
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
    let text = RichText::new(name)
        .font(font)
        .color(if hovered { p.link } else { p.muted });
    let response = ui
        .add(
            egui::Label::new(if hovered { text.underline() } else { text })
                .truncate()
                .sense(Sense::click()),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("Ouvrir sur GitHub : {url}"));
    if response.clicked() {
        open_path(Path::new(url));
    }
}

fn pr_badge(ui: &mut Ui, p: &Palette, pr: &Pr) {
    let color = match pr.state {
        PrState::Open => p.sage,
        PrState::Draft => p.muted,
        PrState::Merged => p.violet,
        PrState::Closed => p.red,
    };
    let response = ui
        .add(
            egui::Label::new(RichText::new(github::pr_label(pr)).small().color(color))
                .sense(Sense::click()),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(&pr.url);
    if response.clicked() {
        open_path(Path::new(&pr.url));
    }
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Opens a file, folder or URL with the system's default app.
fn open_path(path: &Path) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    if let Ok(mut child) = std::process::Command::new(opener)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || child.wait());
    }
}

#[allow(clippy::too_many_arguments)]
fn branch_picker(
    ui: &mut Ui,
    p: &Palette,
    index: usize,
    status: &RepoStatus,
    branches: &Branches,
    merged: Option<Group<BranchItem>>,
    filter: &mut String,
    requests: &mut Vec<(usize, Request)>,
) {
    let name = labels::branch_label(status);
    let trigger = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.set_max_width(ui.available_width() - 24.0);
            let text = ui.add(
                egui::Label::new(RichText::new(&name).heading().color(p.text))
                    .truncate()
                    .sense(Sense::click()),
            );
            let (rect, chevron) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
            let hovered = text.hovered() || chevron.hovered();
            paint_chevron(ui, rect, if hovered { p.text } else { p.muted });
            text.union(chevron)
        })
        .inner
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(&name);

    #[cfg(debug_assertions)]
    if std::env::var("RAMO_BRANCHES").is_ok_and(|i| i.parse() == Ok(index)) {
        Popup::open_id(ui.ctx(), Popup::default_response_id(&trigger));
    }
    // The popup opens on the side with more room and fits there: the window never grows for it.
    let window = ui.ctx().content_rect();
    let below = window.bottom() - trigger.rect.bottom();
    let above = trigger.rect.top() - window.top();
    let (align, room) = if below >= above {
        (egui::RectAlign::BOTTOM_START, below)
    } else {
        (egui::RectAlign::TOP_START, above)
    };
    // Filter row, gaps and frame.
    const CHROME: f32 = 72.0;
    const MIN_LIST: f32 = 60.0;
    let list_height = (room - CHROME).clamp(MIN_LIST, 340.0);
    // Only a list that fits neither above nor below grows the window. Measured from the
    // branch name, not the window, so the growth does not undo itself.
    if above < CHROME + MIN_LIST
        && Popup::is_id_open(ui.ctx(), Popup::default_response_id(&trigger))
    {
        need_height(ui.ctx(), trigger.rect.bottom() + CHROME + MIN_LIST + 8.0);
    }
    Popup::menu(&trigger)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .width(380.0)
        .align(align)
        .align_alternatives(&[])
        .show(|ui| {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(group) = merged {
                        let prune = ui
                            .button(format!("Supprimer les mergées ({})", group.items.len()))
                            .on_hover_text("Supprimer en local les branches dont la PR est mergée");
                        if prune.clicked() {
                            requests.push((
                                index,
                                Request::AskDeleteBranches(ConfirmBranches {
                                    groups: vec![group],
                                }),
                            ));
                            ui.close();
                        }
                    }
                    ui.add(
                        egui::TextEdit::singleline(filter)
                            .hint_text("Filtrer les branches")
                            .align(egui::Align2::LEFT_CENTER)
                            .desired_width(f32::INFINITY),
                    );
                });
            });
            ui.add_space(4.0);
            let query = filter.clone();
            let mut chosen = false;
            egui::ScrollArea::vertical()
                .max_height(list_height)
                .show(ui, |ui| {
                    let mut entry = |ui: &mut Ui, name: &str| {
                        let current = status.branch.as_deref() == Some(name);
                        if ui.selectable_label(current, name).clicked() {
                            if !current {
                                requests.push((index, Request::Switch(name.to_owned())));
                            }
                            chosen = true;
                            ui.close();
                        }
                    };
                    for name in branches
                        .local
                        .iter()
                        .filter(|b| labels::matches_filter(b, &query))
                    {
                        entry(ui, name);
                    }
                    let remote: Vec<_> = branches
                        .remote_only
                        .iter()
                        .filter(|b| labels::matches_filter(b, &query))
                        .collect();
                    if !remote.is_empty() {
                        ui.add_space(6.0);
                        ui.label(RichText::new("Sur le dépôt distant").small().color(p.muted));
                        for name in remote {
                            entry(ui, name);
                        }
                    }
                });
            if chosen {
                filter.clear();
            }
        });
}

fn paint_chevron(ui: &Ui, rect: Rect, color: Color32) {
    paint_chevron_scaled(ui, rect, color, false, 4.0);
}

fn paint_chevron_scaled(ui: &Ui, rect: Rect, color: Color32, up: bool, half: f32) {
    let c = rect.center();
    let dy = if up { -half / 2.0 } else { half / 2.0 };
    ui.painter().line(
        vec![
            pos2(c.x - half, c.y - dy),
            pos2(c.x, c.y + dy),
            pos2(c.x + half, c.y - dy),
        ],
        Stroke::new(1.6, color),
    );
}

fn paint_fetch(ui: &Ui, rect: Rect, color: Color32) {
    let painter = ui.painter();
    let stroke = Stroke::new(1.6, color);
    let x = rect.center().x;
    let tip = rect.bottom() - 4.0;
    painter.line_segment([pos2(x, rect.top()), pos2(x, tip)], stroke);
    painter.line(
        vec![
            pos2(x - 4.0, tip - 4.0),
            pos2(x, tip),
            pos2(x + 4.0, tip - 4.0),
        ],
        stroke,
    );
    painter.line_segment(
        [
            pos2(rect.left(), rect.bottom()),
            pos2(rect.right(), rect.bottom()),
        ],
        stroke,
    );
}

fn paint_fork(ui: &Ui, rect: Rect, color: Color32) {
    let painter = ui.painter();
    let stroke = Stroke::new(1.4, color);
    let r = 2.0;
    let (left, right) = (
        pos2(rect.left() + r, rect.top() + r),
        pos2(rect.right() - r, rect.top() + r),
    );
    let bottom = pos2(rect.center().x, rect.bottom() - r);
    for center in [left, right, bottom] {
        painter.circle_stroke(center, r, stroke);
    }
    let join = pos2(rect.center().x, rect.center().y + 1.0);
    painter.line(
        vec![pos2(left.x, left.y + r), pos2(left.x, join.y - 2.0), join],
        stroke,
    );
    painter.line(
        vec![
            pos2(right.x, right.y + r),
            pos2(right.x, join.y - 2.0),
            join,
        ],
        stroke,
    );
    painter.line_segment([join, pos2(bottom.x, bottom.y - r)], stroke);
}

fn paint_cross(ui: &Ui, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.4, color);
    let r = rect.shrink(rect.width() * 0.1);
    ui.painter()
        .line_segment([r.left_top(), r.right_bottom()], stroke);
    ui.painter()
        .line_segment([r.right_top(), r.left_bottom()], stroke);
}

fn paint_folder(ui: &Ui, rect: Rect, color: Color32) {
    let r = rect.shrink2(vec2(1.0, 2.5));
    let stroke = Stroke::new(1.4, color);
    let tab = r.left() + r.width() * 0.4;
    ui.painter().line(
        vec![
            pos2(r.left(), r.bottom()),
            pos2(r.left(), r.top()),
            pos2(tab, r.top()),
            pos2(tab + 2.0, r.top() + 2.0),
            pos2(r.right(), r.top() + 2.0),
            pos2(r.right(), r.bottom()),
            pos2(r.left(), r.bottom()),
        ],
        stroke,
    );
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let p = theme::palette(&ctx);
        self.drain();
        if !self.sources.is_empty()
            && self
                .last_refresh
                .is_none_or(|t| t.elapsed() >= REFRESH_EVERY)
        {
            self.refresh(&ctx);
        }
        if !self.rows.is_empty()
            && self
                .last_auto_fetch
                .is_none_or(|t| t.elapsed() >= FETCH_EVERY)
        {
            self.last_auto_fetch = Some(Instant::now());
            for index in 0..self.rows.len() {
                self.start(&ctx, index, Request::Fetch);
            }
        }
        ctx.request_repaint_after(REFRESH_EVERY);
        ctx.data_mut(|d| d.insert_temp(overlay_id(), 0.0_f32));
        #[cfg(debug_assertions)]
        {
            if std::env::var_os("RAMO_PRUNE").is_some()
                && self.confirm_branches.is_none()
                && all_settled(&self.rows)
            {
                self.confirm_branches = self.prune_all();
            }
            if std::env::var_os("RAMO_CLEAN").is_some()
                && self.confirm_clean.is_none()
                && all_settled(&self.rows)
                && let Some(Some(confirm)) = self.clean_all()
            {
                self.confirm_clean = Some(confirm);
            }
            if std::env::var_os("RAMO_DISCARD").is_some()
                && self.confirm_discard.is_none()
                && all_settled(&self.rows)
                && let Some((index, row, files)) =
                    self.rows
                        .iter()
                        .enumerate()
                        .find_map(|(i, r)| match &r.status {
                            Some(Ok(s)) if !s.files.is_empty() => Some((i, r, &s.files)),
                            _ => None,
                        })
            {
                self.confirm_discard = Some(discard_confirm(index, row, files));
            }
            if std::env::var_os("RAMO_CONFIRM").is_some()
                && self.confirm.is_none()
                && let Some((index, wt)) = self.rows.iter().enumerate().find_map(|(i, r)| {
                    r.worktrees
                        .iter()
                        .find(|w| w.tree.branch.is_some())
                        .map(|w| (i, w))
                })
            {
                self.confirm = Some(ConfirmRemove::new(index, wt, &self.rows[index].prs));
            }
            debug_snapshot(&ctx, &self.rows);
        }

        if self.sources.is_empty() {
            egui::CentralPanel::default_margins().show(ui, |ui| self.welcome(ui));
            return;
        }

        let header = egui::Panel::top("source")
            .frame(
                Frame::new()
                    .fill(p.base)
                    .inner_margin(Margin::symmetric(16, 10))
                    .stroke(Stroke::NONE),
            )
            .show(ui, |ui| self.header(ui));
        let lanes = egui::CentralPanel::default_margins()
            .frame(
                Frame::new()
                    .fill(p.base)
                    .stroke(Stroke::new(1.0, p.hairline)),
            )
            .show(ui, |ui| self.lanes(ui));
        self.confirm_remove(&ctx);
        self.confirm_clean(&ctx);
        self.confirm_branches(&ctx);
        self.confirm_discard(&ctx);
        if self.confirm.is_none() && self.confirm_clean.is_none() {
            // Measured again next time: the folders change.
            self.sizes.clear();
        }
        // The central panel's 1 px frame, top and bottom.
        self.fit_height(&ctx, header.response.rect.height() + lanes.inner + 2.0);
    }
}

fn source_label(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
        Some(relative) => format!("~/{}", relative.display()),
        None => path.display().to_string(),
    }
}

/// Every repo loaded, with no fetch or status call under way.
#[cfg(debug_assertions)]
fn all_settled(rows: &[Row]) -> bool {
    rows.iter()
        .all(|r| r.status.is_some() && !r.busy && !r.loading)
}

/// Dev aid: `RAMO_SNAPSHOT=out.ppm` saves the window once every repo has loaded, then exits.
#[cfg(debug_assertions)]
fn debug_snapshot(ctx: &egui::Context, rows: &[Row]) {
    use std::sync::OnceLock;
    static STARTED: OnceLock<Instant> = OnceLock::new();
    static SENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Ok(path) = std::env::var("RAMO_SNAPSHOT") else {
        return;
    };
    static SETTLED: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let started = *STARTED.get_or_init(Instant::now);
    ctx.request_repaint_after(Duration::from_millis(100));
    let mut settled = SETTLED.lock().unwrap();
    if !all_settled(rows) {
        *settled = None;
        return;
    }
    // Long enough for a modal opened on settling to finish fading in.
    let since = *settled.get_or_insert_with(Instant::now);
    if started.elapsed() < Duration::from_secs(2)
        || since.elapsed() < Duration::from_millis(600)
        || SENT.swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
        egui::ScreenshotCallback::new(move |image| {
            let [w, h] = image.size;
            let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
            for pixel in &image.pixels {
                bytes.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
            }
            let _ = std::fs::write(&path, bytes);
            std::process::exit(0);
        }),
    ));
}
