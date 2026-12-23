use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, Popup, PopupCloseBehavior,
    Rect, RichText, Sense, Stroke, Ui, pos2, vec2,
};
use ramo::git::{self, Borrow, Branches, Change, RepoStatus, Synced, Worktree};
use ramo::github::{self, Pr, PrState};
use ramo::labels::{self, Tone};
use ramo::text::{Language, tr};
use ramo::workspace::Repo;
use ramo::{desktop, source, trf};

use crate::shell;
use crate::theme::{self, Palette};

const REFRESH_EVERY: Duration = Duration::from_secs(5);
const FETCH_EVERY: Duration = Duration::from_secs(5 * 60);
const GAP: f32 = 10.0;
const LANE_HEIGHT: f32 = 54.0;
/// Until the user resizes the window.
const DEFAULT_SIZE: [f32; 2] = [760.0, 560.0];
/// Enough for the strip's buttons, and for a confirmation.
const MIN_SIZE: [f32; 2] = [640.0, 400.0];
/// Room left on the screen for a desktop panel.
const SCREEN_RESERVE: f32 = 80.0;
/// Below the cards.
const BOTTOM: i8 = 4;

enum Msg {
    Status {
        generation: u64,
        index: usize,
        result: Result<Box<Snapshot>, String>,
    },
    ActionDone {
        generation: u64,
        index: usize,
        result: Result<Synced, String>,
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
    /// None for a branch without a worktree.
    path: Option<PathBuf>,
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
    everything: bool,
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

struct BlockedRepo {
    changes: Vec<Change>,
    counts: HashMap<String, (u32, u32)>,
    selected: bool,
}

/// One item per group: a repo is synced over all its blocking changes, or not at all.
struct ConfirmSync {
    groups: Vec<Group<BlockedRepo>>,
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
                path: Some(wt.tree.path.clone()),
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

/// The merged worktrees, then the merged branches that have none.
fn everything_group(index: usize, row: &Row) -> Option<Group<CleanItem>> {
    let worktrees = clean_group(index, row).into_iter().flat_map(|g| g.items);
    let branches = branch_group(index, row).into_iter().flat_map(|g| g.items);
    let items: Vec<_> = worktrees
        .chain(branches.map(|item| CleanItem {
            path: None,
            branch: item.name,
            pr: item.pr,
            dirty: 0,
            selected: true,
        }))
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
            everything: false,
            groups,
            delete_branches: true,
        })
    }

    fn removals(&self, group: &Group<CleanItem>) -> Vec<git::Removal> {
        group
            .items
            .iter()
            .filter(|item| item.selected)
            .filter_map(|item| {
                Some(git::Removal {
                    path: item.path.clone()?,
                    force: item.dirty > 0,
                    branch: self.delete_branches.then(|| item.branch.clone()),
                })
            })
            .collect()
    }

    /// The ticked branches that have no worktree.
    fn lone_branches(group: &Group<CleanItem>) -> Vec<String> {
        group
            .items
            .iter()
            .filter(|item| item.selected && item.path.is_none())
            .map(|item| item.branch.clone())
            .collect()
    }
}

/// "Frees about 5.7 GB.", or what is known so far while some folders are measured.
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
        (0, _) => tr("Nothing to free.", "Rien à libérer.").to_owned(),
        (_, 0) => trf!(
            "Frees about {}.",
            "Libère environ {}.",
            labels::size_label(total)
        ),
        (n, p) if p == n => {
            tr("Measuring the space freed…", "Calcul de l'espace libéré…").to_owned()
        }
        _ => trf!(
            "Frees at least {} (still measuring…).",
            "Libère au moins {} (calcul en cours…).",
            labels::size_label(total)
        ),
    }
}

/// "… in api?" for one repo, "… in 3 repos?" for several.
fn scope_title<T>(what: &str, groups: &[Group<T>]) -> String {
    match groups {
        [one] => trf!("{what} in {}?", "{what} de {} ?", one.repo),
        many => trf!("{what} in {} repos?", "{what} de {} dépôts ?", many.len()),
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
        .link(
            RichText::new(if all {
                tr("Untick all", "Tout décocher")
            } else {
                tr("Tick all", "Tout cocher")
            })
            .small(),
        )
        .clicked()
    {
        for flag in &mut flags {
            **flag = !all;
        }
    }
}

/// A box to tick, filled when it is.
fn tick(ui: &mut Ui, p: &Palette, selected: &mut bool) {
    let (rect, response) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
    if response.clicked() {
        *selected = !*selected;
    }
    let edge = match response.hovered() || response.has_focus() {
        true => p.text,
        false => p.muted,
    };
    let (fill, stroke) = match *selected {
        true => (p.link, Stroke::NONE),
        false => (Color32::TRANSPARENT, Stroke::new(1.2, edge)),
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(4),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    if *selected {
        let mark = [(4.0, 8.2), (7.0, 11.0), (12.0, 5.2)]
            .map(|(x, y)| rect.min + vec2(x, y))
            .to_vec();
        ui.painter().line(mark, Stroke::new(1.6, p.raised));
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand);
}

fn tick_line(ui: &mut Ui, p: &Palette, selected: &mut bool, text: &str) {
    ui.horizontal(|ui| {
        tick(ui, p, selected);
        let label = egui::Label::new(RichText::new(text).color(p.text))
            .truncate()
            .sense(Sense::click());
        if ui.add(label).on_hover_text(text).clicked() {
            *selected = !*selected;
        }
    });
}

/// The lines of a menu: room around them, and a fill that shows on the menu's own.
fn menu_look(ui: &mut Ui, p: &Palette) {
    ui.spacing_mut().button_padding = vec2(10.0, 6.0);
    let widgets = &mut ui.visuals_mut().widgets;
    widgets.hovered.weak_bg_fill = p.base;
    widgets.active.weak_bg_fill = p.hairline;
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
        tick(ui, p, selected);
        ui.add_space(8.0);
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

/// A changed file to read, not to tick: its path, cut to fit, and its details.
fn change_line(
    ui: &mut Ui,
    p: &Palette,
    indented: bool,
    counts: &HashMap<String, (u32, u32)>,
    change: &Change,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    change_details(&mut row, p, counts, change);
    row.with_layout(Layout::left_to_right(Align::Center), |ui| {
        if indented {
            ui.add_space(24.0);
        }
        ui.add(egui::Label::new(RichText::new(&change.path).color(p.text)).truncate())
            .on_hover_text(&change.path);
    });
}

/// The lines added and removed by a change, and what it is, from right to left.
fn change_details(ui: &mut Ui, p: &Palette, counts: &HashMap<String, (u32, u32)>, change: &Change) {
    let (added, removed) = counts.get(&change.path).copied().unwrap_or_default();
    if removed > 0 {
        ui.label(RichText::new(format!("−{removed}")).small().color(p.red));
    }
    if added > 0 {
        ui.label(RichText::new(format!("+{added}")).small().color(p.sage));
    }
    let (_, word) = labels::change_label(change.kind);
    ui.label(RichText::new(word).small().color(p.muted));
}

fn delete_label(count: usize) -> String {
    trf!("Delete ({count})", "Supprimer ({count})")
}

/// The frame, title, intro, Cancel and red button shared by the confirmations; `body` returns
/// how many items are ticked, which `go` puts on that button. Some(true) to go ahead.
fn confirm_modal(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    intro: &str,
    go: fn(usize) -> String,
    body: impl FnOnce(&mut Ui) -> usize,
) -> Option<bool> {
    let p = theme::palette(ctx);
    let mut decision = None;
    let modal = egui::Modal::new(egui::Id::unique(id))
        .backdrop_color(Color32::TRANSPARENT)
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
                let remove = egui::Button::new(strong(go(selected)).color(Color32::WHITE))
                    .fill(p.red)
                    .stroke(Stroke::NONE)
                    .min_size(vec2(124.0, 32.0));
                if ui.add_enabled(selected > 0, remove).clicked() {
                    decision = Some(true);
                }
                if ui
                    .add(
                        egui::Button::new(strong(tr("Cancel", "Annuler")))
                            .min_size(vec2(96.0, 32.0)),
                    )
                    .clicked()
                {
                    decision = Some(false);
                }
            });
        });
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
    SyncOver(Vec<Change>),
    Switch(String),
    Borrow(PathBuf),
    GiveBack,
    AskRemove(ConfirmRemove),
    AskClean(ConfirmClean),
    Clean {
        removals: Vec<git::Removal>,
        branches: Vec<String>,
    },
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
    syncing: bool,
    // The changes the last sync was blocked by, until the question about them is asked.
    blocked: Option<Vec<Change>>,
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
        syncing: false,
        blocked: None,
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
    focused: bool,
    picking: bool,
    confirm: Option<ConfirmRemove>,
    confirm_clean: Option<ConfirmClean>,
    confirm_branches: Option<ConfirmBranches>,
    confirm_discard: Option<ConfirmDiscard>,
    confirm_sync: Option<ConfirmSync>,
    last_auto_fetch: Option<Instant>,
    // While the "Clean up" menu is open every worktree status is loaded, to tell which
    // merged worktrees still have uncommitted work.
    want_worktree_status: bool,
    // Worktree folder sizes while a removal is being confirmed; None while measured.
    sizes: HashMap<PathBuf, Option<u64>>,
    window_size: [f32; 2],
    // Since when the window has a size that is not saved yet.
    resized: Option<Instant>,
    icon: egui::TextureHandle,
    // The source whose repos are at the top of the list, named in the header.
    heading: usize,
}

pub fn run(overrides: Vec<PathBuf>) -> anyhow::Result<()> {
    let persist = overrides.is_empty();
    let initial = if persist {
        source::load_saved(&source::config_file())
    } else {
        overrides
    };
    let window_size = initial_size();
    let icon = egui::IconData {
        rgba: include_bytes!("../assets/icons/ramo-128.rgba").to_vec(),
        width: 128,
        height: 128,
    };
    let image = egui::ColorImage::from_rgba_unmultiplied([128, 128], &icon.rgba);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!(
                "{} {}",
                desktop::APP_NAME,
                env!("CARGO_PKG_VERSION")
            ))
            .with_app_id(desktop::APP_ID)
            .with_inner_size(window_size)
            .with_min_inner_size(MIN_SIZE)
            .with_decorations(false)
            .with_transparent(true)
            // Windows, macOS and X11 use it; Wayland takes the desktop file's icon instead.
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native(
        desktop::APP_NAME,
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            #[cfg(windows)]
            if let Some(window) = cc.winit_window() {
                // The shadow comes with a frame of the system, seen through the corners.
                winit::platform::windows::WindowExtWindows::set_undecorated_shadow(
                    &**window, false,
                );
            }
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
                focused: true,
                picking: false,
                confirm: None,
                confirm_clean: None,
                confirm_branches: None,
                confirm_discard: None,
                confirm_sync: None,
                last_auto_fetch: None,
                want_worktree_status: false,
                sizes: HashMap::new(),
                window_size,
                resized: None,
                icon: cc.egui_ctx.load_texture(
                    "icon",
                    image,
                    egui::TextureOptions::LINEAR
                        .with_mipmap_mode(Some(egui::TextureFilter::Linear)),
                ),
                heading: 0,
            };
            app.load_sources(initial);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

fn initial_size() -> [f32; 2] {
    let [width, height] = source::saved_window_size(&source::config_file()).unwrap_or(DEFAULT_SIZE);
    [
        width.max(MIN_SIZE[0]),
        forced_height().unwrap_or(height).max(MIN_SIZE[1]),
    ]
}

/// Dev aid: `RAMO_HEIGHT` sets the window height, and no size is saved.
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

/// A confirmation stays inside a narrow window.
fn modal_width(ctx: &egui::Context) -> f32 {
    (ctx.content_rect().width() - 80.0).min(460.0)
}

/// What is left of the window for a confirmation's list, so that its buttons stay in sight.
fn modal_list_height(ctx: &egui::Context) -> f32 {
    (ctx.content_rect().height() - 360.0).clamp(40.0, 300.0)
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
                (row.syncing, row.blocked) = (false, None);
            }
            self.confirm = None;
            self.confirm_clean = None;
            self.confirm_branches = None;
            self.confirm_discard = None;
            self.confirm_sync = None;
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
            self.source_error = Some(trf!("{}: {e}", "{} : {e}", path.display()));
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
        row.syncing = matches!(request, Request::Sync | Request::SyncOver(_));
        row.error = None;
        let path = row.repo.path.clone();
        let (tx, ctx, generation) = (self.tx.clone(), ctx.clone(), self.generation);
        std::thread::spawn(move || {
            let mut synced = Synced::Done;
            let result = match request {
                Request::Fetch => git::fetch(&path),
                Request::Sync => git::sync(&path).map(|s| synced = s),
                Request::SyncOver(changes) => git::sync_over(&path, &changes).map(|s| synced = s),
                Request::Switch(target) => git::switch(&path, &target),
                Request::Borrow(worktree) => git::borrow(&path, &worktree),
                Request::GiveBack => git::give_back(&path),
                Request::Clean { removals, branches } => {
                    let total = removals.len() + branches.len();
                    git::clean(&path, &removals, &branches, |done| {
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
            .map(|()| synced)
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
                Pick::Folder => dialog
                    .set_title(tr("Choose a git folder", "Choisir un dossier git"))
                    .pick_folder(),
                Pick::Workspace => dialog
                    .set_title(tr(
                        "Choose a workspace file",
                        "Choisir un fichier workspace",
                    ))
                    .add_filter(
                        tr("VS Code workspace", "Workspace VS Code"),
                        &["code-workspace"],
                    )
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
                            // Asked before the "Clean up" menu opened: ask again now.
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
                    row.syncing = false;
                    row.progress = None;
                    match result {
                        Ok(Synced::Done) => {}
                        Ok(Synced::Blocked(changes)) => row.blocked = Some(changes),
                        Err(e) => row.error = Some(e),
                    }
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
                    tr("Choose the git repo to follow, or a .code-workspace file to follow several.", "Choisissez le dépôt git à suivre, ou un fichier .code-workspace pour en suivre plusieurs."),
                )
                .color(p.muted),
            );
            ui.add_space(20.0);
            ui.add_enabled_ui(!self.picking, |ui| {
                let primary = egui::Button::new(
                    strong(tr("Choose a git folder", "Choisir un dossier git")).color(p.base),
                )
                .fill(p.link)
                .stroke(Stroke::NONE)
                .min_size(vec2(240.0, 34.0));
                if ui.add(primary).clicked() {
                    self.pick(&ctx, Pick::Folder);
                }
                ui.add_space(4.0);
                let secondary = egui::Button::new(strong(tr("Choose a workspace file", "Choisir un fichier workspace")))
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

    fn strip(&mut self, ui: &mut Ui) {
        shell::grip(ui, ui.max_rect(), "strip");
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            ui.add(egui::Image::new((self.icon.id(), vec2(40.0, 40.0))));
            if self.sources.is_empty() {
                return;
            }
            ui.add_space(8.0);
            ui.add_enabled_ui(!self.rows.is_empty(), |ui| self.strip_actions(ui));
        });
        if !self.sources.is_empty() {
            ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                ui.add_space(10.0);
                self.strip_sources(ui);
            });
        }
    }

    fn strip_actions(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let fetch_all = shell::strip_button(ui, tr("Fetch all", "Tout fetch"), shell::paint_fetch)
            .on_hover_text(tr(
                "Get what is new in every repo",
                "Récupérer les nouveautés de tous les dépôts",
            ));
        if fetch_all.clicked() {
            for index in 0..self.rows.len() {
                self.start(&ctx, index, Request::Fetch);
            }
        }
        self.sync_all(ui);
        let clean = shell::strip_button(ui, tr("Clean up", "Nettoyer"), shell::paint_scissors)
            .on_hover_text(
                tr("Delete at once, in every repo, the worktrees and branches whose PR is merged", "Supprimer d'un coup, dans tous les dépôts, les worktrees et les branches dont la PR est mergée"),
            );
        #[cfg(debug_assertions)]
        if std::env::var_os("RAMO_MENU").is_some() {
            Popup::open_id(&ctx, Popup::default_response_id(&clean));
        }
        let open = Popup::menu(&clean)
            .align(egui::RectAlign::RIGHT_START)
            .gap(8.0)
            .show(|ui| {
                menu_look(ui, theme::palette(&ctx));
                ui.set_min_width(180.0);
                let worktrees: usize = self.rows.iter().map(|r| merged_worktrees(r).count()).sum();
                let ready = self.clean_all();
                let pending = worktrees > 0 && ready.is_none();
                let prune = self.prune_all();
                let branches: usize = prune
                    .as_ref()
                    .map_or(0, |c| c.groups.iter().map(|g| g.items.len()).sum());
                let checking = tr(
                    "Checking the worktrees for changed files…",
                    "Vérification des fichiers modifiés des worktrees…",
                );
                let all = worktrees + branches;
                let entry = ui
                    .add_enabled(
                        all > 0 && !pending,
                        egui::Button::new(trf!("Everything merged ({all})", "Tout ({all})")),
                    )
                    .on_hover_text(tr(
                        "The merged worktrees and branches, in one go",
                        "Les worktrees et les branches mergés, en une seule fois",
                    ))
                    .on_disabled_hover_text(match pending {
                        true => checking,
                        false => tr("Nothing merged to delete", "Rien de mergé à supprimer"),
                    });
                if entry.clicked() {
                    self.confirm_clean = self.everything().flatten();
                    ui.close();
                }
                ui.separator();
                let entry = ui
                    .add_enabled(
                        worktrees > 0 && !pending,
                        egui::Button::new(trf!(
                            "Merged worktrees ({worktrees})",
                            "Worktrees mergés ({worktrees})"
                        )),
                    )
                    .on_disabled_hover_text(if pending {
                        checking
                    } else {
                        tr(
                            "No worktree whose PR is merged",
                            "Aucun worktree dont la PR est mergée",
                        )
                    });
                if entry.clicked() {
                    self.confirm_clean = ready.flatten();
                    ui.close();
                }
                let entry = ui
                    .add_enabled(
                        branches > 0,
                        egui::Button::new(trf!(
                            "Merged branches ({branches})",
                            "Branches mergées ({branches})"
                        )),
                    )
                    .on_disabled_hover_text(tr(
                        "No local branch whose PR is merged",
                        "Aucune branche locale dont la PR est mergée",
                    ));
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
    }

    fn sync_all(&mut self, ui: &mut Ui) {
        let (indexes, names): (Vec<_>, Vec<_>) = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.busy)
            .filter(|(_, row)| matches!(&row.status, Some(Ok(s)) if labels::to_sync(s)))
            .map(|(index, row)| (index, row.repo.name.as_str()))
            .unzip();
        let button = ui
            .add_enabled_ui(!indexes.is_empty(), |ui| {
                shell::strip_button(ui, tr("Sync all", "Tout sync"), shell::paint_sync)
            })
            .inner
            .on_hover_text(trf!(
                "Pull then push the commits of: {}",
                "Récupérer puis envoyer les commits de : {}",
                names.join(", ")
            ))
            .on_disabled_hover_text(tr(
                "No commit to pull or push",
                "Aucun commit à récupérer ni à envoyer",
            ));
        if button.clicked() {
            for index in indexes {
                self.start(ui.ctx(), index, Request::Sync);
            }
        }
    }

    fn choose_language(&mut self, language: Language) {
        language.speak();
        if let Err(e) = source::save_language(&source::config_file(), language) {
            self.source_error = Some(e.to_string());
        }
    }

    fn strip_sources(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui.ctx());
        let ctx = ui.ctx().clone();
        let sources = ui
            .add_enabled_ui(!self.picking, |ui| {
                shell::strip_button(ui, "Sources", shell::paint_folders)
            })
            .inner
            .on_hover_text(tr(
                "Repos followed, and language",
                "Dépôts suivis, et langue",
            ));
        #[cfg(debug_assertions)]
        if std::env::var_os("RAMO_SOURCES").is_some() {
            Popup::open_id(&ctx, Popup::default_response_id(&sources));
        }
        Popup::menu(&sources)
            .align(egui::RectAlign::RIGHT_END)
            .gap(8.0)
            .show(|ui| {
                menu_look(ui, p);
                ui.set_min_width(312.0);
                let mut remove = None;
                // The rest of the menu.
                const CHROME: f32 = 220.0;
                egui::ScrollArea::vertical()
                    .max_height(ctx.content_rect().height() - CHROME)
                    .show(ui, |ui| {
                        ui.set_max_width(312.0);
                        for (index, source) in self.sources.iter().enumerate() {
                            if source_line(ui, p, source) {
                                remove = Some(index);
                            }
                        }
                    });
                if let Some(index) = remove {
                    ui.close();
                    self.remove_source(index);
                }
                ui.separator();
                if ui
                    .button(tr("Add a git folder…", "Ajouter un dossier git…"))
                    .clicked()
                {
                    ui.close();
                    self.pick(&ctx, Pick::Folder);
                }
                if ui
                    .button(tr("Add a workspace…", "Ajouter un workspace…"))
                    .clicked()
                {
                    ui.close();
                    self.pick(&ctx, Pick::Workspace);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.set_max_width(312.0);
                    let widgets = &mut ui.visuals_mut().widgets;
                    for look in [&mut widgets.inactive, &mut widgets.hovered] {
                        look.bg_stroke = egui::Stroke::new(1.0, p.muted);
                    }
                    ui.add_space(10.0);
                    ui.label(RichText::new(tr("Language", "Langue")).color(p.muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(10.0);
                        for (language, name) in [
                            (Language::French, "Français"),
                            (Language::English, "English"),
                        ] {
                            let chosen = Language::current() == language;
                            if ui.radio(chosen, name).clicked() && !chosen {
                                ui.close();
                                self.choose_language(language);
                            }
                        }
                    });
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(concat!("Ramo ", env!("CARGO_PKG_VERSION")))
                            .small()
                            .color(p.muted),
                    );
                });
            });
    }

    fn header(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui.ctx());
        shell::grip(ui, ui.max_rect().expand(GAP), "header");
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                shell::window_buttons(ui, p);
                if let Some(source) = self.sources.get(self.heading) {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        source_title(ui, p, source);
                    });
                }
            });
        });
        if let Some(error) = self
            .source_error
            .as_ref()
            .filter(|_| !self.sources.is_empty())
        {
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
            .backdrop_color(Color32::TRANSPARENT)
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
                    RichText::new(trf!(
                        "Delete the worktree {}?",
                        "Supprimer le worktree {} ?",
                        folder_name(&confirm.path)
                    ))
                    .heading()
                    .color(p.text),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(trf!(
                        "The folder {} will be deleted.",
                        "Le dossier {} sera supprimé.",
                        source_label(&confirm.path)
                    ))
                    .color(p.muted),
                );
                ui.add_space(4.0);
                ui.label(RichText::new(freed_label(sizes, [&confirm.path])).color(p.text));
                if let Some(branch) = &confirm.branch {
                    ui.add_space(8.0);
                    tick_line(
                        ui,
                        p,
                        &mut confirm.delete_branch,
                        &trf!(
                            "Delete the branch {branch} too",
                            "Supprimer aussi la branche {branch}"
                        ),
                    );
                    let note = match (&confirm.pr, confirm.delete_branch) {
                        (Some(pr), _) if pr.state == PrState::Merged => Some((
                            trf!(
                                "{}: its work is in the main branch.",
                                "{} : son travail est dans la branche principale.",
                                github::pr_label(pr)
                            ),
                            p.muted,
                        )),
                        (pr, true) => Some((
                            trf!(
                                "{}: the commits nobody has pulled will be lost.",
                                "{} : les commits que personne n'a récupérés seront perdus.",
                                pr.as_ref()
                                    .map_or(tr("No PR", "Pas de PR").to_owned(), github::pr_label)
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
                        RichText::new(trf!(
                            "Its {} will be lost.",
                            "Ses {} seront perdus.",
                            labels::files_label(confirm.dirty)
                        ))
                        .color(p.red),
                    );
                }
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let remove =
                        egui::Button::new(strong(tr("Delete", "Supprimer")).color(Color32::WHITE))
                            .fill(p.red)
                            .stroke(Stroke::NONE)
                            .min_size(vec2(104.0, 32.0));
                    if ui.add(remove).clicked() {
                        decision = Some(true);
                    }
                    if ui
                        .add(
                            egui::Button::new(strong(tr("Cancel", "Annuler")))
                                .min_size(vec2(96.0, 32.0)),
                        )
                        .clicked()
                    {
                        decision = Some(false);
                    }
                });
            });
        if modal.should_close() && decision.is_none() {
            decision = Some(false);
        }
        if let Some(remove) = decision {
            let confirm = self.confirm.take().expect("checked above");
            if remove {
                self.start(
                    ctx,
                    confirm.index,
                    Request::Clean {
                        removals: vec![git::Removal {
                            path: confirm.path,
                            force: confirm.dirty > 0,
                            branch: confirm.branch.filter(|_| confirm.delete_branch),
                        }],
                        branches: Vec::new(),
                    },
                );
            }
        }
    }

    fn confirm_clean(&mut self, ctx: &egui::Context) {
        if let Some(confirm) = &self.confirm_clean {
            let paths: Vec<_> = confirm
                .groups
                .iter()
                .flat_map(|g| g.items.iter().filter_map(|i| i.path.clone()))
                .collect();
            self.measure(ctx, paths.iter());
        }
        let sizes = &self.sizes;
        let Some(confirm) = &mut self.confirm_clean else {
            return;
        };
        let (what, intro) = match confirm.everything {
            true => (
                tr(
                    "Delete everything merged",
                    "Supprimer tout ce qui est mergé",
                ),
                tr(
                    "Their PR is merged, their work is in the main branch. The ticked worktrees and branches will be deleted on this PC; the branches of the remote stay.",
                    "Leur PR est mergée, leur travail est dans la branche principale. Les worktrees et branches cochés seront supprimés en local ; les branches du dépôt distant ne bougent pas.",
                ),
            ),
            false => (
                tr(
                    "Delete the merged worktrees",
                    "Supprimer les worktrees mergés",
                ),
                tr(
                    "Their PR is merged, their work is in the main branch. The ticked folders will be deleted.",
                    "Leur PR est mergée, leur travail est dans la branche principale. Les dossiers cochés seront supprimés.",
                ),
            ),
        };
        let title = scope_title(what, &confirm.groups);
        let decision = confirm_modal(ctx, "clean-worktrees", &title, intro, delete_label, |ui| {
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
                let branch = RichText::new(&item.branch).font(FontId::new(13.0, theme::branch()));
                let (name, sub, hover) = match &item.path {
                    Some(path) => (
                        RichText::new(folder_name(path)).font(FontId::new(13.0, theme::medium())),
                        Some(branch),
                        path.display().to_string(),
                    ),
                    None => (branch, None, item.branch.clone()),
                };
                check_line(ui, p, &mut item.selected, name, sub, &hover, |ui| {
                    if let Some(path) = &item.path {
                        ui.label(
                            RichText::new(match sizes.get(path) {
                                Some(Some(bytes)) => labels::size_label(*bytes),
                                _ => "…".to_owned(),
                            })
                            .small()
                            .color(p.muted),
                        );
                    }
                    if item.dirty > 0 {
                        ui.label(
                            RichText::new(labels::files_label(item.dirty))
                                .small()
                                .color(p.red),
                        );
                    }
                    pr_badge(ui, p, &item.pr);
                });
            });
            let items = || confirm.groups.iter().flat_map(|g| &g.items);
            if items().any(|item| item.path.is_some()) {
                ui.add_space(8.0);
                tick_line(
                    ui,
                    p,
                    &mut confirm.delete_branches,
                    match confirm.everything {
                        true => tr(
                            "Delete the branches of the worktrees too",
                            "Supprimer aussi les branches des worktrees",
                        ),
                        false => tr(
                            "Delete their branches too",
                            "Supprimer aussi leurs branches",
                        ),
                    },
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(freed_label(
                        sizes,
                        items()
                            .filter(|item| item.selected)
                            .filter_map(|item| item.path.as_ref()),
                    ))
                    .color(p.text),
                );
            }
            let dirty = items()
                .filter(|item| item.selected && item.dirty > 0)
                .count() as u32;
            if dirty > 0 {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(trf!(
                        "{} with changed files: these changes will be lost.",
                        "{} avec des fichiers modifiés : ces modifications seront perdues.",
                        labels::worktrees_label(dirty)
                    ))
                    .color(p.red),
                );
            }
            items().filter(|item| item.selected).count()
        });
        if let Some(remove) = decision {
            let confirm = self.confirm_clean.take().expect("checked above");
            if remove {
                for group in &confirm.groups {
                    let removals = confirm.removals(group);
                    let branches = ConfirmClean::lone_branches(group);
                    if !removals.is_empty() || !branches.is_empty() {
                        self.start(ctx, group.index, Request::Clean { removals, branches });
                    }
                }
            }
        }
    }

    fn confirm_branches(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &mut self.confirm_branches else {
            return;
        };
        let title = scope_title(
            tr(
                "Delete the merged branches",
                "Supprimer les branches mergées",
            ),
            &confirm.groups,
        );
        let decision = confirm_modal(
            ctx,
            "delete-branches",
            &title,
            tr(
                "Their PR is merged, their work is in the main branch. The ticked branches will be deleted on this PC; those of the remote stay.",
                "Leur PR est mergée, leur travail est dans la branche principale. Les branches cochées seront supprimées en local ; celles du dépôt distant ne bougent pas.",
            ),
            delete_label,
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
            tr("Discard changes", "Supprimer les modifications"),
            std::slice::from_ref(&confirm.group),
        );
        let decision = confirm_modal(
            ctx,
            "discard",
            &title,
            tr(
                "Changed files go back to the last commit, new files are deleted.",
                "Les fichiers modifiés reviennent à leur version du dernier commit, les nouveaux fichiers sont supprimés.",
            ),
            delete_label,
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
                        check_line(
                            ui,
                            p,
                            &mut item.selected,
                            RichText::new(&item.change.path),
                            None,
                            &format!("{}, {word}", item.change.path),
                            |ui| change_details(ui, p, counts, &item.change),
                        );
                    },
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(tr(
                        "This cannot be undone: what is not committed will be lost.",
                        "Irréversible : ce qui n'est pas commité sera perdu.",
                    ))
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

    /// Asks about every repo whose sync was blocked, once all the syncs under way are over:
    /// a question that grows while it is read could be answered too fast.
    fn ask_blocked(&mut self) {
        if self.asking() || self.rows.iter().any(|row| row.syncing) {
            return;
        }
        let groups: Vec<_> = self
            .rows
            .iter_mut()
            .enumerate()
            .filter_map(|(index, row)| {
                let changes = row.blocked.take()?;
                Some(Group {
                    index,
                    repo: row.repo.name.clone(),
                    items: vec![BlockedRepo {
                        changes,
                        counts: row.counts.clone(),
                        selected: true,
                    }],
                })
            })
            .collect();
        if !groups.is_empty() {
            self.confirm_sync = Some(ConfirmSync { groups });
        }
    }

    /// Whether a confirmation is open.
    fn asking(&self) -> bool {
        self.confirm.is_some()
            || self.confirm_clean.is_some()
            || self.confirm_branches.is_some()
            || self.confirm_discard.is_some()
            || self.confirm_sync.is_some()
    }

    fn confirm_sync(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &mut self.confirm_sync else {
            return;
        };
        let title = scope_title(
            tr("Overwrite changed files", "Écraser les fichiers modifiés"),
            &confirm.groups,
        );
        let decision = confirm_modal(
            ctx,
            "sync-over",
            &title,
            tr(
                "Git cannot pull over these files. Their changes will be deleted, then the sync goes on. Other changed files stay as they are.",
                "Git ne peut pas récupérer les commits par-dessus ces fichiers. Leurs modifications seront supprimées, puis le sync reprendra. Les autres fichiers modifiés ne bougent pas.",
            ),
            |count| trf!("Delete and sync ({count})", "Supprimer et sync ({count})"),
            |ui| {
                let p = theme::palette(ui.ctx());
                let several = confirm.groups.len() > 1;
                egui::ScrollArea::vertical()
                    .max_height(modal_list_height(ui.ctx()))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for group in &mut confirm.groups {
                            for item in &mut group.items {
                                if several {
                                    ui.add_space(6.0);
                                    tick_line(ui, p, &mut item.selected, &group.repo);
                                }
                                for change in &item.changes {
                                    change_line(ui, p, several, &item.counts, change);
                                }
                            }
                        }
                    });
                ui.add_space(8.0);
                ui.label(
                    RichText::new(tr(
                        "This cannot be undone: what is not committed will be lost.",
                        "Irréversible : ce qui n'est pas commité sera perdu.",
                    ))
                    .color(p.red),
                );
                confirm
                    .groups
                    .iter()
                    .flat_map(|g| &g.items)
                    .filter(|item| item.selected)
                    .map(|item| item.changes.len())
                    .sum()
            },
        );
        if let Some(overwrite) = decision {
            let confirm = self.confirm_sync.take().expect("checked above");
            if overwrite {
                for group in confirm.groups {
                    for item in group.items.into_iter().filter(|item| item.selected) {
                        self.start(ctx, group.index, Request::SyncOver(item.changes));
                    }
                }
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

    /// The merged worktrees and branches together, like [`Self::clean_all`].
    fn everything(&self) -> Option<Option<ConfirmClean>> {
        self.clean_all()?;
        let groups: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| everything_group(i, r))
            .collect();
        Some(ConfirmClean::new(groups).map(|confirm| ConfirmClean {
            everything: true,
            ..confirm
        }))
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

    /// Saves the size the user gives the window, once they are done resizing it.
    fn remember_size(&mut self, ctx: &egui::Context) {
        const SETTLED: Duration = Duration::from_millis(500);
        if forced_height().is_some() {
            return;
        }
        if shell::is_filling(ctx) {
            self.resized = None;
            return;
        }
        // The size asked for at start is in the system's points, whatever egui's zoom.
        let size: [f32; 2] = (ctx.viewport_rect().size() * ctx.zoom_factor())
            .round()
            .into();
        // Minimized, some systems say the window has no size.
        if size[0] < MIN_SIZE[0] || size[1] < MIN_SIZE[1] {
            return;
        }
        if size != self.window_size {
            self.window_size = size;
            self.resized = Some(Instant::now());
            ctx.request_repaint_after(SETTLED);
        } else if self.resized.is_some_and(|t| t.elapsed() >= SETTLED) {
            self.save_size();
        }
    }

    /// Just under the last card, as far as the screen allows.
    fn fit_height(&self, ctx: &egui::Context, content: f32) {
        let max = ctx
            .input(|i| i.viewport().monitor_size)
            .map_or(f32::INFINITY, |m| m.y - SCREEN_RESERVE);
        let height = content.min(max).max(MIN_SIZE[1]).ceil();
        let width = ctx.viewport_rect().width();
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(width, height)));
    }

    fn save_size(&mut self) {
        self.resized = None;
        if let Err(e) = source::save_window_size(&source::config_file(), self.window_size) {
            self.source_error = Some(e.to_string());
        }
    }

    /// Returns the height of all the cards, scrolled or not.
    fn lanes(&mut self, ui: &mut Ui) -> f32 {
        let mut requests = Vec::new();
        let mut heading = 0;
        // The bar goes in the margin, always there: no jump in width when it shows.
        ui.spacing_mut().scroll.floating_allocated_width = 0.0;
        let shown = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.set_max_width(ui.available_width() - 11.0);
                let top = ui.clip_rect().top();
                let mut next = 0;
                let mut open_source = |ui: &mut Ui, index: usize| {
                    if section_head(ui, &self.sources[index], index > 0) < top {
                        heading = index;
                    }
                };
                for (index, row) in self.rows.iter_mut().enumerate() {
                    while next <= row.source {
                        open_source(ui, next);
                        next += 1;
                    }
                    lane(ui, index, row, &mut requests);
                }
                while next < self.sources.len() {
                    open_source(ui, next);
                    next += 1;
                }
            });
        if self.heading != heading {
            self.heading = heading;
            ui.ctx().request_repaint();
        }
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
    let dot = tone.map_or(p.hairline, |t| p.tone(t));
    card(p).show(ui, |ui| {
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
                        busy_indicator(ui);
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
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;
                        let (at, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                        let name = repo_name(ui, p, &row.repo);
                        if let Some(url) = &row.web {
                            github_link(ui, p, url, name.rect.height());
                        }
                        let center = pos2(at.center().x, name.rect.center().y);
                        ui.painter().circle_filled(center, 4.0, dot);
                    });
                    match &row.status {
                        None => {
                            ui.label(RichText::new("…").heading().color(p.muted));
                        }
                        Some(Err(e)) => {
                            ui.label(
                                RichText::new(tr("Status unavailable", "Statut indisponible"))
                                    .heading()
                                    .color(p.text),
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
    ui.add_space(GAP);
}

fn card(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.lane)
        .stroke(Stroke::new(1.0, p.hairline))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 10))
}

/// What a framed button says.
fn strong(label: impl Into<String>) -> RichText {
    RichText::new(label).font(FontId::new(14.0, theme::medium()))
}

fn sync_button(ui: &mut Ui, p: &Palette, status: &RepoStatus, tone: Tone) -> egui::Response {
    let label = labels::sync_label(status);
    let button = match p.on_tone(tone) {
        Some(on) => egui::Button::new(strong(label).color(on))
            .fill(p.tone(tone))
            .stroke(Stroke::NONE),
        None => egui::Button::new(strong(label).color(p.muted)),
    };
    ui.add(button.min_size(vec2(104.0, 32.0)))
        .on_hover_text(match tone {
            Tone::Unpublished => tr(
                "Publish the branch to origin",
                "Publier la branche sur origin",
            ),
            _ => tr(
                "Pull then push the commits (git pull, git push)",
                "Récupérer puis envoyer les commits (git pull, git push)",
            ),
        })
}

fn fetch_button(ui: &mut Ui, p: &Palette) -> egui::Response {
    let response = ui.add(egui::Button::new("").min_size(vec2(32.0, 32.0)));
    let color = match ui.is_enabled() {
        true => p.text,
        false => p.muted,
    };
    let glyph = Rect::from_center_size(response.rect.center(), vec2(17.0, 17.0));
    shell::paint_fetch(ui, glyph, color);
    response.on_hover_text(tr(
        "Fetch: get what is new without touching the branch",
        "Fetch : récupérer les nouveautés sans toucher à la branche",
    ))
}

/// Stands in for `ui.spinner()`, which repaints the window at every frame for as long as it
/// shows: this one moves in steps, eight times a second.
fn busy_indicator(ui: &mut Ui) {
    const DOTS: usize = 8;
    const STEP: f64 = 0.125;
    let size = ui.style().spacing.interact_size.y;
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::new(egui::Role::ProgressIndicator));
    if !ui.is_rect_visible(rect) {
        return;
    }
    let time = ui.input(|i| i.time);
    // Just past the next step, so that the frame it wakes shows that step.
    ui.ctx().request_repaint_after(Duration::from_secs_f64(
        STEP - time.rem_euclid(STEP) + 0.002,
    ));
    let head = (time / STEP) as usize % DOTS;
    let color = ui.visuals().strong_text_color();
    let radius = size * 0.5 - 3.0;
    for dot in 0..DOTS {
        let age = (head + DOTS - dot) % DOTS;
        let angle = dot as f32 / DOTS as f32 * std::f32::consts::TAU;
        ui.painter().circle_filled(
            rect.center() + radius * vec2(angle.cos(), angle.sin()),
            2.0,
            color.gamma_multiply(1.0 - age as f32 / DOTS as f32),
        );
    }
}

fn worktrees_button(ui: &mut Ui, p: &Palette, count: usize, open: bool) -> egui::Response {
    let color = if open { p.link } else { p.text };
    // Room on the left for the fork glyph.
    let mut button = egui::Button::new(strong(format!("       Worktrees {count}")).color(color))
        .min_size(vec2(0.0, 32.0));
    if open {
        button = button.stroke(Stroke::new(1.0, p.link));
    }
    let response = ui.add(button).on_hover_text(if open {
        tr("Hide the worktrees", "Masquer les worktrees")
    } else {
        tr("Show the worktrees", "Afficher les worktrees")
    });
    let glyph = Rect::from_center_size(
        pos2(response.rect.left() + 17.0, response.rect.center().y),
        vec2(12.0, 14.0),
    );
    paint_fork(ui, glyph, color);
    response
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
                    egui::Link::new(RichText::new(trf!("Give back to {name}", "Rendre à {name}")).small()),
                )
                .on_hover_text(trf!(
                    "{} comes from the worktree {name}: put the main checkout back on its previous branch, and give this one back to the worktree",
                    "{} vient du worktree {name} : remettre le checkout principal sur sa branche d'avant et rendre la branche au worktree",
                    borrow.branch
                ));
            if give_back.clicked() {
                requests.push((index, Request::GiveBack));
            }
        }
        if let Some(elapsed) = row.fetched.and_then(|t| t.elapsed().ok()) {
            let font = egui::TextStyle::Small.resolve(ui.style());
            let text = labels::fetched_ago(elapsed);
            let galley = ui.painter().layout_no_wrap(text, font, p.muted);
            // The least useful part goes first when it would run under the buttons.
            if galley.size().x <= ui.available_width() {
                ui.label(galley);
            }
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
const FILE_HEIGHT: f32 = 30.0;
const WORKTREE_HEIGHT: f32 = 36.0;
/// Past these, a list scrolls on its own instead of stretching the window.
const FILE_LIST_HEIGHT: f32 = 8.0 * FILE_HEIGHT;
const WORKTREE_LIST_HEIGHT: f32 = 7.0 * WORKTREE_HEIGHT;

/// A framed list in a card, then an optional last line that deletes; true when clicked.
fn framed_list(
    ui: &mut Ui,
    p: &Palette,
    salt: (&str, usize),
    height: f32,
    lines: impl FnOnce(&mut Ui),
    delete: Option<(&str, bool, &str)>,
) -> bool {
    ui.add_space(GAP);
    let mut clicked = false;
    Frame::new()
        .stroke(Stroke::new(1.0, p.hairline))
        .corner_radius(CornerRadius::same(6))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.scope(|ui| {
                // The bar takes its own room instead of floating over the buttons.
                ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                ui.visuals_mut().widgets.inactive.bg_fill = p.muted.gamma_multiply(0.6);
                egui::ScrollArea::vertical()
                    .id_salt(salt)
                    .max_height(height)
                    .min_scrolled_height(height)
                    .auto_shrink([false, true])
                    .show(ui, lines);
            });
            if let Some((label, enabled, hover)) = delete {
                separator(ui, p, ui.cursor().top(), ui.max_rect().x_range());
                clicked = ui
                    .add_enabled_ui(enabled, |ui| delete_line(ui, p, label))
                    .inner
                    .on_hover_text(hover)
                    .clicked();
            }
        });
    clicked
}

fn separator(ui: &Ui, p: &Palette, y: f32, x: egui::Rangef) {
    ui.painter().hline(x, y + 0.5, Stroke::new(1.0, p.hairline));
}

fn delete_line(ui: &mut Ui, p: &Palette, label: &str) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), FILE_HEIGHT), Sense::click());
    let color = match ui.is_enabled() {
        true => p.red,
        false => p.red.gamma_multiply(0.5),
    };
    if ui.is_enabled() && response.hovered() {
        ui.painter().rect_filled(
            rect.shrink2(vec2(1.0, 1.0)),
            CornerRadius {
                sw: 5,
                se: 5,
                ..CornerRadius::ZERO
            },
            p.raised,
        );
    }
    let glyph = Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(16.0, 16.0));
    shell::paint_trash(ui, glyph, color);
    ui.painter().text(
        pos2(glyph.right() + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::TextStyle::Small.resolve(ui.style()),
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn file_list(
    ui: &mut Ui,
    p: &Palette,
    index: usize,
    row: &Row,
    files: &[Change],
    requests: &mut Vec<(usize, Request)>,
) {
    let (repo, counts) = (&row.repo.path, &row.counts);
    let label = trf!(
        "Discard changes ({})",
        "Supprimer les modifications ({})",
        files.len()
    );
    let hover = tr(
        "Back to the last commit: changed files restored, new files deleted",
        "Revenir au dernier commit : fichiers modifiés restaurés, nouveaux fichiers supprimés",
    );
    let discard = framed_list(
        ui,
        p,
        ("files", index),
        FILE_LIST_HEIGHT,
        |ui| {
            for (n, change) in files.iter().take(FILES_SHOWN).enumerate() {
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
                    ui.allocate_exact_size(vec2(ui.available_width(), FILE_HEIGHT), Sense::click());
                // The pointer, not the response: over the cross, the line itself is not hovered.
                let pointed = ui.rect_contains_pointer(rect);
                if pointed && !deleted {
                    ui.painter()
                        .rect_filled(rect.shrink(1.0), CornerRadius::same(5), p.raised);
                }
                if n > 0 {
                    separator(ui, p, rect.top(), rect.x_range());
                }
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect.shrink2(vec2(10.0, 0.0)))
                        .layout(Layout::right_to_left(Align::Center)),
                );
                if pointed && !row.busy {
                    let cross = shell::bare_button(
                        &mut child,
                        p,
                        tr("Discard this change", "Supprimer cette modification"),
                        p.red,
                        shell::paint_cross,
                    );
                    if cross.clicked() {
                        requests.push((
                            index,
                            Request::AskDiscard(discard_confirm(
                                index,
                                row,
                                std::slice::from_ref(change),
                            )),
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
                                .font(FontId::new(14.0, theme::medium()))
                                .color(letter_color),
                        ),
                    );
                    let (dir, name) = match change.path.rsplit_once('/') {
                        Some((dir, name)) => (format!("{dir}/"), name),
                        None => (String::new(), change.path.as_str()),
                    };
                    let mut job = egui::text::LayoutJob::default();
                    let font = FontId::new(14.0, egui::FontFamily::Proportional);
                    job.append(&dir, 0.0, egui::TextFormat::simple(font.clone(), p.muted));
                    job.append(name, 0.0, egui::TextFormat::simple(font, p.text));
                    ui.add(egui::Label::new(job).truncate().selectable(false));
                });
                let response = response.on_hover_text(if deleted {
                    format!("{}, {word}", change.path)
                } else {
                    trf!(
                        "{}, {word}: click to open it",
                        "{}, {word} : cliquer pour l'ouvrir",
                        change.path
                    )
                });
                if response.clicked() && !deleted {
                    open_path(&repo.join(&change.path));
                }
            }
            if files.len() > FILES_SHOWN {
                ui.label(
                    RichText::new(trf!(
                        "and {} more",
                        "et {} autres",
                        files.len() - FILES_SHOWN
                    ))
                    .small()
                    .color(p.muted),
                );
            }
        },
        Some((&label, !row.busy, hover)),
    );
    if discard {
        requests.push((
            index,
            Request::AskDiscard(discard_confirm(index, row, files)),
        ));
    }
}

fn worktree_list(
    ui: &mut Ui,
    p: &Palette,
    index: usize,
    row: &Row,
    requests: &mut Vec<(usize, Request)>,
) {
    let merged = merged_worktrees(row).count();
    let label = trf!(
        "Delete merged ({merged})",
        "Supprimer les mergés ({merged})"
    );
    let hover = tr(
        "Delete at once the worktrees whose PR is merged",
        "Supprimer d'un coup les worktrees dont la PR est mergée",
    );
    let clean = framed_list(
        ui,
        p,
        ("worktrees", index),
        WORKTREE_LIST_HEIGHT,
        |ui| {
            for (i, wt) in row.worktrees.iter().enumerate() {
                worktree_row(ui, p, index, row, wt, i == 0, requests);
            }
        },
        (merged > 0).then_some((&label, !row.busy && row.worktrees_checked, hover)),
    );
    if clean && let Some(confirm) = ConfirmClean::new(clean_group(index, row).into_iter().collect())
    {
        requests.push((index, Request::AskClean(confirm)));
    }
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
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), WORKTREE_HEIGHT), Sense::hover());
    if !first {
        separator(ui, p, rect.top(), rect.x_range());
    }
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(10.0, 0.0)))
            .layout(Layout::right_to_left(Align::Center)),
    );
    child.add_enabled_ui(!row.busy, |ui| {
        if lent.is_none() {
            let remove =
                shell::bare_button(ui, p, tr("Delete this worktree", "Supprimer ce worktree"), p.red, shell::paint_trash);
            if remove.clicked() {
                requests.push((
                    index,
                    Request::AskRemove(ConfirmRemove::new(index, wt, &row.prs)),
                ));
            }
        }
        if lent.is_some() {
            let give_back = ui
                .add(egui::Button::new(strong(tr("Give back", "Rendre")).size(13.0)).min_size(vec2(80.0, 26.0)))
                .on_hover_text(tr("Put the main checkout back on its previous branch, and give this one back to the worktree", "Remettre le checkout principal sur sa branche d'avant et rendre la branche au worktree"));
            if give_back.clicked() {
                requests.push((index, Request::GiveBack));
            }
        } else if wt.tree.branch.is_some() {
            let dirty = wt.status.as_ref().map_or(0, |s| s.changed);
            let hover = match (&row.borrow, dirty) {
                (Some(other), _) => trf!("First give {} back to its worktree", "Rendez d'abord {} à son worktree", other.branch),
                (None, 0) => tr("Switch the main checkout to this branch, to test it on your local environment", "Passer le checkout principal sur cette branche, pour la tester sur votre environnement local").to_owned(),
                (None, n) => trf!(
                    "Switch the main checkout to this branch. The worktree's {} stay in the worktree.",
                    "Passer le checkout principal sur cette branche. Les {} du worktree restent dans le worktree.",
                    labels::files_label(n)
                ),
            };
            let test_here = ui
                .add_enabled(
                    row.borrow.is_none(),
                    egui::Button::new(strong(tr("Test here", "Tester ici")).size(13.0)).min_size(vec2(80.0, 26.0)),
                )
                .on_hover_text(&hover)
                .on_disabled_hover_text(&hover);
            if test_here.clicked() {
                requests.push((index, Request::Borrow(wt.tree.path.clone())));
            }
        }
    });
    child.spacing_mut().item_spacing.x = 12.0;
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
        child
            .label(
                RichText::new(labels::touched_ago(elapsed))
                    .small()
                    .color(color),
            )
            .on_hover_text(tr("Last change", "Dernière modification"));
    }
    if let Some(status) = &wt.status {
        for part in labels::details(status).into_iter().rev() {
            // Its branch is on the line already.
            let part = part
                .trim_start_matches("branche ")
                .trim_end_matches(" branch");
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
            RichText::new(tr("in the main checkout", "dans le checkout principal"))
                .small()
                .color(p.cyan),
        );
    }
    // A narrow window has room for the state only, then for the name, then for the branch.
    const LEGIBLE: f32 = 24.0;
    if child.available_width() < LEGIBLE {
        return;
    }
    let path = wt.tree.path.display().to_string();
    child.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let name = RichText::new(folder_name(&wt.tree.path))
            .font(FontId::new(14.0, theme::medium()))
            .color(p.text);
        ui.add(egui::Label::new(name).truncate())
            .on_hover_text(&path);
        if ui.available_width() < LEGIBLE {
            return;
        }
        let branch = match (&wt.tree.branch, lent) {
            (Some(branch), _) => branch.clone(),
            (None, Some(loan)) => loan.branch.clone(),
            (None, None) => tr("(detached HEAD)", "(HEAD détachée)").to_owned(),
        };
        ui.add(egui::Label::new(RichText::new(&branch).color(p.muted)).truncate())
            .on_hover_text(path);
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

/// Above a source's repos: its title, unless the header shows it, and its loading error.
/// Returns where it starts.
fn section_head(ui: &mut Ui, source: &Source, titled: bool) -> f32 {
    let p = theme::palette(ui.ctx());
    let top = ui.cursor().top();
    if titled {
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            source_title(ui, p, source);
        });
        ui.add_space(GAP);
    }
    if let Some(error) = &source.error {
        card(p).stroke(Stroke::new(1.0, p.red)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(error).small().color(p.error())).wrap());
        });
        ui.add_space(GAP);
    }
    top
}

/// A source in the menu, with a cross to remove it; true when that is clicked.
fn source_line(ui: &mut Ui, p: &Palette, source: &Source) -> bool {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(4.0);
            let cross = shell::bare_button(
                ui,
                p,
                tr("Remove this source", "Retirer cette source"),
                p.red,
                shell::paint_cross,
            );
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(10.0);
                ui.add(egui::Label::new(source_label(&source.path)).truncate())
                    .on_hover_text(source.path.display().to_string());
            });
            cross.clicked()
        })
        .inner
    })
    .inner
}

fn source_title(ui: &mut Ui, p: &Palette, source: &Source) {
    let path = source.path.display().to_string();
    ui.add(
        egui::Label::new(RichText::new(&source.title).heading().color(p.text)).selectable(false),
    )
    .on_hover_text(&path);
    ui.add(
        egui::Label::new(
            RichText::new(source_label(&source.path))
                .small()
                .color(p.muted),
        )
        .selectable(false)
        .truncate(),
    )
    .on_hover_text(path);
}

/// The repo's name, which opens its folder.
fn repo_name(ui: &mut Ui, p: &Palette, repo: &Repo) -> egui::Response {
    let id = ui.next_auto_id();
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
    let text = RichText::new(&repo.name)
        .font(FontId::new(12.0, theme::medium()))
        .color(if hovered { p.link } else { p.muted });
    let response = ui
        .add(
            egui::Label::new(if hovered { text.underline() } else { text })
                .truncate()
                .sense(Sense::click()),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(trf!(
            "Open the folder {}",
            "Ouvrir le dossier {}",
            source_label(&repo.path)
        ));
    if response.clicked() {
        open_path(&repo.path);
    }
    response
}

fn github_link(ui: &mut Ui, p: &Palette, url: &str, height: f32) {
    let (rect, response) = ui.allocate_exact_size(vec2(14.0, height), Sense::click());
    // The glyph sits low in its line.
    ui.painter().text(
        rect.center() - vec2(0.0, 1.0),
        egui::Align2::CENTER_CENTER,
        egui::special_emojis::GITHUB,
        FontId::new(13.0, egui::FontFamily::Proportional),
        if response.hovered() { p.link } else { p.muted },
    );
    let response = response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(trf!("Open on GitHub: {url}", "Ouvrir sur GitHub : {url}"));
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
            ui.set_max_width((ui.available_width() - 24.0).max(0.0));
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
    // The popup opens on the side with more room and fits there.
    let window = ui.ctx().content_rect();
    let below = window.bottom() - trigger.rect.bottom();
    let above = trigger.rect.top() - window.top();
    let (align, room) = if below >= above {
        (egui::RectAlign::BOTTOM_START, below)
    } else {
        (egui::RectAlign::TOP_START, above)
    };
    // Filter row, gaps and frame.
    const CHROME: f32 = 76.0;
    let list_height = (room - CHROME).clamp(60.0, 340.0);
    Popup::menu(&trigger)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .width(380.0)
        .align(align)
        .align_alternatives(&[])
        .show(|ui| {
            menu_look(ui, p);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(group) = merged {
                        let label = trf!(
                            "Delete merged ({})",
                            "Supprimer les mergées ({})",
                            group.items.len()
                        );
                        let prune = ui
                            .add(
                                egui::Button::new(strong(label))
                                    .fill(p.lane)
                                    .stroke(Stroke::new(1.0, p.hairline))
                                    .min_size(vec2(0.0, 32.0)),
                            )
                            .on_hover_text(tr(
                                "Delete on this PC the branches whose PR is merged",
                                "Supprimer en local les branches dont la PR est mergée",
                            ));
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
                            .hint_text(tr("Filter the branches", "Filtrer les branches"))
                            .frame(
                                Frame::new()
                                    .fill(p.base)
                                    .stroke(Stroke::new(1.0, p.hairline))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(10, 6)),
                            )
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
                    let selection = &mut ui.visuals_mut().selection;
                    selection.bg_fill = p.link.gamma_multiply(0.25);
                    selection.stroke.color = p.text;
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
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(tr("On the remote", "Sur le dépôt distant"))
                                    .small()
                                    .color(p.muted),
                            );
                        });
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

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let p = theme::palette(&ctx);
        self.drain();
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        let since_refresh = self.last_refresh.map(|t| t.elapsed());
        let regained = focused && !self.focused;
        if !self.sources.is_empty() && refresh_due(since_refresh, focused, regained) {
            self.refresh(&ctx);
        }
        self.focused = focused;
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
        self.ask_blocked();
        self.remember_size(&ctx);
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

        shell::background(ui, p);
        egui::Panel::left("strip")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(shell::STRIP)
            .frame(Frame::new())
            .show(ui, |ui| self.strip(ui));
        let header = egui::Panel::top("header")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin::symmetric(14, GAP as i8)))
            .show(ui, |ui| self.header(ui));
        let body = Frame::new().inner_margin(Margin {
            left: 14,
            right: 3,
            top: 0,
            bottom: BOTTOM,
        });
        let cards = egui::CentralPanel::default_margins()
            .frame(body)
            .show(ui, |ui| match self.sources.is_empty() {
                true => {
                    self.welcome(ui);
                    None
                }
                false => Some(self.lanes(ui)),
            });
        if shell::resize_edges(ui)
            && let Some(cards) = cards.inner
        {
            let header = header.response.rect.height();
            self.fit_height(&ctx, header + cards + f32::from(BOTTOM));
        }
        if self.asking() {
            shell::dim(ui);
        }
        self.confirm_remove(&ctx);
        self.confirm_clean(&ctx);
        self.confirm_branches(&ctx);
        self.confirm_discard(&ctx);
        self.confirm_sync(&ctx);
        if self.confirm.is_none() && self.confirm_clean.is_none() {
            // Measured again next time: the folders change.
            self.sizes.clear();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.resized.is_some() {
            self.save_size();
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}

/// Polling waits while the window is in the background, but a refresh asked for (none
/// since) still runs: it follows an action or a change of sources.
fn refresh_due(since_last: Option<Duration>, focused: bool, regained: bool) -> bool {
    match since_last {
        None => true,
        Some(elapsed) => focused && (regained || elapsed >= REFRESH_EVERY),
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

/// Dev aid: `RAMO_SNAPSHOT=out.pam` saves the window once every repo has loaded, then exits.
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
            let mut bytes = format!(
                "P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
            )
            .into_bytes();
            for pixel in &image.pixels {
                bytes.extend_from_slice(&pixel.to_srgba_unmultiplied());
            }
            let _ = std::fs::write(&path, bytes);
            std::process::exit(0);
        }),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polls_only_while_focused() {
        let due = Some(REFRESH_EVERY);
        assert!(refresh_due(due, true, false));
        assert!(!refresh_due(due, false, false));
    }

    #[test]
    fn regaining_focus_refreshes_at_once() {
        let recent = Some(Duration::from_secs(1));
        assert!(refresh_due(recent, true, true));
        assert!(!refresh_due(recent, true, false));
    }

    #[test]
    fn a_requested_refresh_runs_in_the_background() {
        assert!(refresh_due(None, false, false));
    }
}
