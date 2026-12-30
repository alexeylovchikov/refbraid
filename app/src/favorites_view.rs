//! The Favorites panel: favourite repositories, optionally in groups (drag a repository onto a
//! group to put it there, onto the free space below to take it out; drag a group between the
//! others to put them in the order wanted, onto one to put it inside), each with its current
//! branch and what there is to push or pull. Clicking one makes it the open repository.
//!
//! The branch and counts are read by background threads, so a long list never slows the start
//! or the window down; until they arrive the rows show the names only.

use crate::app::{App, Dialog};
use crate::i18n::{tr, trf};
use crate::git;
use crate::settings::{FavGroup, FavRepo};
use crate::theme::{self, Icon};
use eframe::egui::{self, Color32, FontId, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the panel shows about a repository.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FavInfo {
    /// Current branch; None when detached (then `head` is the short hash).
    pub branch: Option<String>,
    pub head: String,
    /// Commits to push / to pull (compared with the upstream branch, as of the last fetch).
    pub ahead: usize,
    pub behind: usize,
    pub upstream: Option<String>,
    /// Changed tracked files not committed yet.
    pub changes: usize,
    /// The folder is gone or is no longer a repository.
    pub missing: bool,
    /// The last "Fetch All" failed for it (e.g. it needs a password).
    pub fetch_error: Option<String>,
    /// What the last "Update All" did here: how many commits the current branch was moved
    /// forward by (0: it was up to date), or why it was left alone.
    pub update: Option<Result<usize, String>>,
}

/// How long a click on a row waits for a second click before Hide After Choosing hides the panel.
const DOUBLE_CLICK_WAIT: f64 = 0.35;

pub struct FavState {
    info: HashMap<PathBuf, FavInfo>,
    tx: Sender<(PathBuf, FavInfo)>,
    rx: Receiver<(PathBuf, FavInfo)>,
    /// Repositories being read (or fetched) right now.
    loading: HashSet<PathBuf>,
    loaded_at: Option<Instant>,
    fetching: bool,
    /// "Update All" is running; its outcome so far: repositories moved forward, commits
    /// brought, repositories left alone.
    updating: bool,
    updated: (usize, usize, usize),
    /// When to hide the panel after a click chose a repository: a moment later, so that a
    /// double-click still reaches the row (Hide After Choosing).
    hide_at: Option<f64>,
}

impl Default for FavState {
    fn default() -> Self {
        let (tx, rx) = channel();
        FavState { info: HashMap::new(), tx, rx, loading: HashSet::new(), loaded_at: None, fetching: false, updating: false, updated: (0, 0, 0), hide_at: None }
    }
}

impl FavState {
    /// What Favorites has read about a repository.
    pub fn info_of(&self, path: &std::path::Path) -> Option<&FavInfo> {
        self.info.get(path)
    }
}

/// Dragged repository.
#[derive(Clone)]
struct FavDrag(PathBuf);

/// A group (its id) being dragged.
struct GroupDrag(String);

/// Where a dragged group lands on the row of another one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Drop {
    Before,
    Into,
    After,
}

/// The upper part of a row puts the group before it, the lower part after it, the middle inside.
/// After an open group there is what sits in it, so there the lower part means inside too.
fn drop_at(r: Rect, y: f32, open: bool) -> Drop {
    let part = (y - r.top()) / r.height();
    if part < 0.3 {
        Drop::Before
    } else if part > 0.7 && !open {
        Drop::After
    } else {
        Drop::Into
    }
}

/// Read the branch, the push/pull counts and the number of changed files: a few quick
/// local git commands, no network.
pub fn read_info(dir: &Path) -> FavInfo {
    if !dir.is_dir() || git::find_repo_root(dir).is_none() {
        return FavInfo { missing: true, ..FavInfo::default() };
    }
    let mut i = FavInfo::default();
    let b = git::run(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    if b.ok {
        i.branch = Some(b.stdout.trim().to_string());
    }
    i.head = git::run(dir, &["rev-parse", "--short", "HEAD"]).stdout.trim().to_string();
    let up = git::run(dir, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]);
    if up.ok && !up.stdout.trim().is_empty() {
        i.upstream = Some(up.stdout.trim().to_string());
        let c = git::run(dir, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"]).stdout;
        let mut n = c.split_whitespace().map(|x| x.parse::<usize>().unwrap_or(0));
        i.ahead = n.next().unwrap_or(0);
        i.behind = n.next().unwrap_or(0);
    }
    i.changes = git::run(dir, &["status", "--porcelain", "--untracked-files=no", "--ignore-submodules"]).stdout.lines().filter(|l| !l.trim().is_empty()).count();
    i
}

/// Fetch without ever asking for a password: repositories that need one are skipped and
/// marked, so "Fetch All" can't pop up a dozen prompts.
const NO_PROMPT: [(&str, &str); 4] = [("GIT_ASKPASS", ""), ("SSH_ASKPASS", ""), ("SSH_ASKPASS_REQUIRE", "never"), ("GCM_INTERACTIVE", "never")];

/// After a fetch, move the current branch forward to the branch it follows — only when that
/// is a plain fast-forward. Nothing is merged or rebased and nothing is asked: a detached
/// HEAD, a branch that follows none, one that has commits of its own, an operation in
/// progress and local changes that are in the way all leave the repository as it is, with
/// the reason. Ok(n): moved by n commits (0: it was up to date).
pub fn pull_quietly(dir: &Path) -> Result<usize, String> {
    let one = |args: &[&str]| git::run(dir, args);
    if !one(&["symbolic-ref", "--quiet", "--short", "HEAD"]).ok {
        return Err("no branch is checked out".into());
    }
    if !one(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).ok {
        return Err("the branch follows no branch of a server".into());
    }
    let git_dir = one(&["rev-parse", "--absolute-git-dir"]).stdout.trim().to_string();
    if ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "BISECT_LOG", "rebase-merge", "rebase-apply"].iter().any(|f| Path::new(&git_dir).join(f).exists()) {
        return Err("a merge, a rebase or a bisect is in progress".into());
    }
    let counts = one(&["rev-list", "--left-right", "--count", "HEAD...@{u}"]).stdout;
    let mut n = counts.split_whitespace().filter_map(|x| x.parse::<usize>().ok());
    let (ahead, behind) = (n.next().unwrap_or(0), n.next().unwrap_or(0));
    if behind == 0 {
        return Ok(0);
    }
    if ahead > 0 {
        return Err(format!("the branch has commits of its own ({ahead} to push, {behind} to pull): pull it yourself"));
    }
    let out = git::run_env(dir, &NO_PROMPT, &["merge", "--ff-only", "--quiet", "@{u}"]);
    if out.ok {
        Ok(behind)
    } else {
        let why = out.stderr.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("Updating")).unwrap_or("git refused").trim_start_matches("error: ").to_string();
        Err(why)
    }
}

fn fetch_quietly(dir: &Path) -> Option<String> {
    let env = NO_PROMPT;
    let out = git::run_env(dir, &env, &["fetch", "--all", "--prune", "--quiet"]);
    if out.ok {
        None
    } else {
        Some(out.stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("fetch failed").trim().to_string())
    }
}

/// Rows of the panel: groups first (each followed by its subgroups, then its repositories,
/// unless folded), then the repositories without a group. Repositories and subgroups name
/// their group by name; an unknown group counts as none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    /// Index into `fav_groups`, and how deep it sits (0: at the top).
    Group(usize, usize),
    /// Index into `fav_repos`, and how deep it sits (0: in no group).
    Repo(usize, usize),
}

/// Whether a group sits at the top: no parent, or one that is not there.
fn top_level(groups: &[FavGroup], g: &FavGroup) -> bool {
    g.parent.is_empty() || g.parent == g.id || !groups.iter().any(|x| x.id == g.parent)
}

pub fn rows(repos: &[FavRepo], groups: &[FavGroup]) -> Vec<Row> {
    fn emit(gi: usize, depth: usize, repos: &[FavRepo], groups: &[FavGroup], seen: &mut HashSet<usize>, out: &mut Vec<Row>) {
        if !seen.insert(gi) {
            return;
        }
        let g = &groups[gi];
        out.push(Row::Group(gi, depth));
        if g.collapsed {
            // What is inside is still taken, so it does not come up again at the top.
            let mut inner = vec![];
            for (ci, c) in groups.iter().enumerate() {
                if c.parent == g.id && ci != gi {
                    emit(ci, depth + 1, repos, groups, seen, &mut inner);
                }
            }
            return;
        }
        for (ci, c) in groups.iter().enumerate() {
            if c.parent == g.id && ci != gi {
                emit(ci, depth + 1, repos, groups, seen, out);
            }
        }
        out.extend(repos.iter().enumerate().filter(|(_, r)| r.group == g.id).map(|(i, _)| Row::Repo(i, depth + 1)));
    }
    let mut out = vec![];
    let mut seen = HashSet::new();
    for (gi, g) in groups.iter().enumerate() {
        if top_level(groups, g) {
            emit(gi, 0, repos, groups, &mut seen, &mut out);
        }
    }
    // Groups that only point at each other in a circle: shown at the top.
    for gi in 0..groups.len() {
        emit(gi, 0, repos, groups, &mut seen, &mut out);
    }
    let known: HashSet<&str> = groups.iter().map(|g| g.id.as_str()).collect();
    out.extend(repos.iter().enumerate().filter(|(_, r)| !known.contains(r.group.as_str())).map(|(i, _)| Row::Repo(i, 0)));
    out
}

/// Group `name` (an id) and the groups inside it, at any depth.
fn subtree(groups: &[FavGroup], name: &str) -> HashSet<String> {
    let mut out = HashSet::from([name.to_string()]);
    loop {
        let more: Vec<String> = groups.iter().filter(|g| out.contains(&g.parent) && !out.contains(&g.id)).map(|g| g.id.clone()).collect();
        if more.is_empty() {
            return out;
        }
        out.extend(more);
    }
}

/// The names of the groups from the top down to group `id`, for menus: "Work / Backend".
fn group_path(groups: &[FavGroup], id: &str) -> String {
    let name = |id: &str| groups.iter().find(|g| g.id == id).map(|g| g.name.clone()).unwrap_or_default();
    let mut ids = vec![id.to_string()];
    let mut at = id.to_string();
    while let Some(g) = groups.iter().find(|g| g.id == at).filter(|g| !top_level(groups, g)) {
        if ids.contains(&g.parent) {
            break;
        }
        ids.push(g.parent.clone());
        at = g.parent.clone();
    }
    ids.iter().rev().map(|i| name(i)).collect::<Vec<_>>().join(" / ")
}

/// A new group's id: one no group has.
pub fn new_group_id(groups: &[FavGroup]) -> String {
    (1..).map(|n| format!("#{n}")).find(|id| !groups.iter().any(|g| g.id == *id)).unwrap_or_default()
}

/// Put group `name` into `parent` ("" = at the top); not into itself or a group inside it.
pub fn move_group(groups: &mut [FavGroup], name: &str, parent: &str) -> bool {
    if !parent.is_empty() && subtree(groups, name).contains(parent) {
        return false;
    }
    for g in groups.iter_mut().filter(|g| g.id == name) {
        g.parent = parent.to_string();
    }
    true
}

/// Where the groups of one level stand in the list, in the order shown: those next to group
/// `id`, or the ones at the top when there is no such group.
fn level(groups: &[FavGroup], id: &str) -> Vec<usize> {
    let parent = groups.iter().find(|g| g.id == id).filter(|g| !top_level(groups, g)).map(|g| g.parent.as_str());
    (0..groups.len())
        .filter(|&i| match parent {
            Some(p) => groups[i].parent == p && !top_level(groups, &groups[i]),
            None => top_level(groups, &groups[i]),
        })
        .collect()
}

/// Put group `name` just before or after group `by`, on its level; not next to itself or to a
/// group inside it.
pub fn place_group(groups: &mut Vec<FavGroup>, name: &str, by: &str, after: bool) -> bool {
    let Some(target) = groups.iter().find(|g| g.id == by) else { return false };
    let parent = if top_level(groups, target) { String::new() } else { target.parent.clone() };
    if subtree(groups, name).contains(by) {
        return false;
    }
    let Some(from) = groups.iter().position(|g| g.id == name) else { return false };
    let mut g = groups.remove(from);
    g.parent = parent;
    let at = groups.iter().position(|x| x.id == by).map_or(groups.len(), |i| i + usize::from(after));
    groups.insert(at, g);
    true
}

/// Move group `name` one place up or down among the groups of its level.
pub fn shift_group(groups: &mut [FavGroup], name: &str, down: bool) -> bool {
    let row = level(groups, name);
    let Some(k) = row.iter().position(|&i| groups[i].id == name) else { return false };
    let Some(&other) = (if down { row.get(k + 1) } else { k.checked_sub(1).and_then(|k| row.get(k)) }) else { return false };
    groups.swap(row[k], other);
    true
}

/// Order the groups of the level of group `id` ("" = the top level) by name.
pub fn sort_groups(groups: &mut [FavGroup], id: &str) {
    let row = level(groups, id);
    let mut sorted: Vec<FavGroup> = row.iter().map(|&i| groups[i].clone()).collect();
    sorted.sort_by_cached_key(|g| g.name.to_lowercase());
    for (i, g) in row.into_iter().zip(sorted) {
        groups[i] = g;
    }
}

/// Delete group `name`: what was in it, repositories and subgroups, goes to its parent.
pub fn delete_group(groups: &mut Vec<FavGroup>, repos: &mut [FavRepo], name: &str) {
    let Some(g) = groups.iter().find(|g| g.id == name).cloned() else { return };
    let up = if top_level(groups, &g) { String::new() } else { g.parent.clone() };
    groups.retain(|x| x.id != name);
    for x in groups.iter_mut().filter(|x| x.parent == name) {
        x.parent = up.clone();
    }
    for r in repos.iter_mut().filter(|r| r.group == name) {
        r.group = up.clone();
    }
}

/// Put repository `from` into `group` ("" = none), just before `before` or at the end.
pub fn move_repo(list: &mut Vec<FavRepo>, from: &Path, group: &str, before: Option<&Path>) {
    let Some(i) = list.iter().position(|r| r.path == from) else { return };
    if before == Some(from) {
        list[i].group = group.to_string();
        return;
    }
    let mut r = list.remove(i);
    r.group = group.to_string();
    let at = before.and_then(|b| list.iter().position(|x| x.path == b)).unwrap_or(list.len());
    list.insert(at, r);
}

fn repo_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// A square with the repository's first letter, its colour picked from the name.
fn paint_avatar(p: &egui::Painter, rect: Rect, name: &str) {
    let h = name.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    let c = theme::graph_color((h % 8) as u16);
    p.rect_filled(rect, 5.0, c.gamma_multiply(0.75));
    let letter: String = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into());
    p.text(rect.center(), egui::Align2::CENTER_CENTER, letter, FontId::proportional(rect.height() * 0.55), Color32::WHITE);
}

const ROW_H: f32 = 44.0;
const GROUP_H: f32 = 26.0;
/// How far a subgroup and what is in it move right, per level.
const INDENT: f32 = 18.0;

enum Action {
    Open(PathBuf),
    /// One click: in the quick-view tab. A double-click keeps that tab.
    Preview(PathBuf),
    Keep(PathBuf),
    Remove(PathBuf),
    Move { from: PathBuf, group: String, before: Option<PathBuf> },
    Fold(usize),
    RenameGroup(String),
    DeleteGroup(String),
    /// A new group inside this one ("": at the top).
    NewGroup(String),
    MoveGroup { name: String, parent: String },
    /// Put a group next to another one, on its level.
    PlaceGroup { name: String, by: String, after: bool },
    /// To the end of the top level.
    GroupToEnd(String),
    /// One place up or down among the groups of its level.
    ShiftGroup { name: String, down: bool },
    /// Order the groups of the level of this one by name ("": the top level).
    SortGroups(String),
    AddCurrent,
    RemoveCurrent,
    Reveal(PathBuf),
    /// Pull the current branch from the branch it follows (`git pull`), with the window that
    /// asks for a password or passphrase when one is needed.
    Pull(PathBuf),
}

impl App {
    /// Read the favourites in the background (`fetch`: run "git fetch" for each first).
    pub fn load_favorites(&mut self, fetch: bool) {
        let paths: Vec<PathBuf> = self.settings.fav_repos.iter().map(|r| r.path.clone()).filter(|p| !self.fav.loading.contains(p)).collect();
        self.fav.loaded_at = Some(Instant::now());
        self.fav.fetching |= fetch;
        self.read_favorites(paths, fetch, false);
    }

    /// "Update All": fetch every favourite and move its current branch forward where that is
    /// a plain fast-forward; the rest are left as they are and counted.
    pub fn update_favorites(&mut self) {
        let paths: Vec<PathBuf> = self.settings.fav_repos.iter().map(|r| r.path.clone()).filter(|p| !self.fav.loading.contains(p)).collect();
        self.fav.loaded_at = Some(Instant::now());
        self.fav.fetching = true;
        self.fav.updating = true;
        self.fav.updated = (0, 0, 0);
        self.read_favorites(paths, true, true);
    }

    fn read_favorites(&mut self, paths: Vec<PathBuf>, fetch: bool, update: bool) {
        if paths.is_empty() {
            return;
        }
        self.fav.loading.extend(paths.iter().cloned());
        let queue = Arc::new(Mutex::new(paths));
        let workers = queue.lock().map(|q| q.len()).unwrap_or(1).min(4);
        for _ in 0..workers {
            let queue = queue.clone();
            let tx = self.fav.tx.clone();
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                loop {
                    let next = queue.lock().ok().and_then(|mut q| q.pop());
                    let Some(p) = next else { break };
                    let err = if fetch && p.is_dir() { fetch_quietly(&p) } else { None };
                    // A repository that could not be fetched has nothing new to move to.
                    let moved = if update && p.is_dir() && err.is_none() { Some(pull_quietly(&p)) } else { None };
                    let mut info = read_info(&p);
                    info.fetch_error = err;
                    info.update = moved;
                    if tx.send((p, info)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
        }
    }

    /// The open repository changed (commit, pull, outside change…): update its row.
    pub fn refresh_favorite(&mut self, p: &Path) {
        if self.settings.is_fav_repo(p) && !self.fav.loading.contains(p) {
            self.read_favorites(vec![p.to_path_buf()], false, false);
        }
    }

    pub fn poll_favorites(&mut self) {
        let mut moved_open = false;
        while let Ok((p, mut info)) = self.fav.rx.try_recv() {
            self.fav.loading.remove(&p);
            if info.fetch_error.is_none() && !self.fav.fetching {
                // A plain re-read keeps the last fetch result.
                info.fetch_error = self.fav.info.get(&p).and_then(|i| i.fetch_error.clone());
            }
            match &info.update {
                Some(Ok(n)) if *n > 0 => {
                    self.fav.updated.0 += 1;
                    self.fav.updated.1 += n;
                    moved_open |= self.repo.as_ref().is_some_and(|r| r.path == p);
                }
                Some(Err(_)) => self.fav.updated.2 += 1,
                // A plain re-read keeps what the last "Update All" said about the repository.
                None if !self.fav.updating => info.update = self.fav.info.get(&p).and_then(|i| i.update.clone()),
                _ => {}
            }
            if self.fav.updating && info.fetch_error.is_some() {
                self.fav.updated.2 += 1;
            }
            self.fav.info.insert(p, info);
        }
        if moved_open {
            // The branch of the open repository moved under it: show the new commits.
            self.refresh_soon();
        }
        if self.fav.loading.is_empty() {
            self.fav.fetching = false;
            if std::mem::take(&mut self.fav.updating) {
                let (repos, commits, skipped) = self.fav.updated;
                let mut text = if repos == 0 { tr("Every branch was up to date already.").to_string() } else { trf("{} moved forward, {} in all.", &[&format!("{repos} {}", crate::i18n::plural(repos, "repository", "repositories")), &format!("{commits} {}", crate::i18n::plural(commits, "commit", "commits"))]) };
                if skipped > 0 {
                    text.push(' ');
                    text.push_str(&trf("{} left as they are: point at one in Favorites to see why.", &[&skipped]));
                }
                self.notify(crate::app::Toast { title: tr("Update All").to_string(), text, ok: true, at: Instant::now() });
            }
        }
        // Keep the counts fresh while the panel is open.
        if self.show_favorites && self.fav.loading.is_empty() && self.fav.loaded_at.is_none_or(|t| t.elapsed() > Duration::from_secs(120)) {
            self.load_favorites(false);
        }
    }

    pub fn toggle_favorites(&mut self) {
        self.show_favorites = !self.show_favorites;
        if self.show_favorites && self.fav.loaded_at.is_none_or(|t| t.elapsed() > Duration::from_secs(15)) {
            self.load_favorites(false);
        }
    }

    pub fn add_current_to_favorites(&mut self) {
        let Some(p) = self.repo.as_ref().map(|r| r.path.clone()) else { return };
        if !self.settings.is_fav_repo(&p) {
            self.settings.toggle_fav_repo(&p);
            self.save_settings();
            self.read_favorites(vec![p], false, false);
        }
    }

    pub fn toggle_favorite_repo(&mut self, p: &Path) {
        self.settings.toggle_fav_repo(p);
        self.save_settings();
        if self.settings.is_fav_repo(p) {
            self.read_favorites(vec![p.to_path_buf()], false, false);
        }
    }

    fn save_settings(&self) {
        if self.screenshot.is_none() {
            self.settings.save();
        }
    }

    /// Create a group in `parent` (an id; "" = at the top), or rename group `old` (an id).
    pub fn save_fav_group(&mut self, old: Option<&str>, name: &str, parent: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        match old {
            // Only the name changes: everything points at the id.
            Some(o) => {
                for g in self.settings.fav_groups.iter_mut().filter(|g| g.id == o) {
                    g.name = name.to_string();
                }
            }
            None => {
                let id = new_group_id(&self.settings.fav_groups);
                self.settings.fav_groups.push(FavGroup { id, name: name.to_string(), collapsed: false, parent: parent.to_string() });
                self.unfold_fav_group(parent);
            }
        }
        self.save_settings();
    }

    pub fn favorites_panel(&mut self, ui: &mut Ui) {
        if let Some(at) = self.fav.hide_at {
            let now = ui.input(|i| i.time);
            if now >= at {
                self.fav.hide_at = None;
                self.show_favorites = false;
                return;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(at - now));
        }
        let current = self.repo.as_ref().map(|r| r.path.clone());
        let mut act: Option<Action> = None;
        egui::Panel::top("fav_header")
            .exact_size(34.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::BG()))
            .show(ui, |ui| {
                let r = ui.max_rect();
                theme::hline(ui, r.bottom() - 0.5, r.left(), r.right());
                ui.horizontal_centered(|ui| {
                    ui.add_space(12.0);
                    ui.label(RichText::new(tr("Favorites")).strong().color(theme::TEXT()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(6.0);
                        if theme::icon_button_sized(ui, Icon::Minus, tr("Hide"), 22.0, false, true).clicked() {
                            self.show_favorites = false;
                        }
                        self.dock_options(ui, crate::chrome::Dock::Favorites);
                        let busy = !self.fav.loading.is_empty();
                        let any = !self.settings.fav_repos.is_empty();
                        if theme::icon_button_sized(ui, Icon::Fetch, tr("Fetch All: get the news of every repository from its server (repositories that ask for a password are skipped)"), 22.0, false, any && !busy).clicked() {
                            self.load_favorites(true);
                        }
                        if theme::icon_button_sized(ui, Icon::Pull, tr("Update All: fetch every repository and move its current branch forward where that is a plain fast-forward. Nothing is merged or rebased: branches with commits of their own, local changes in the way and repositories that ask for a password are left as they are"), 22.0, false, any && !busy).clicked() {
                            self.update_favorites();
                        }
                        if theme::icon_button_sized(ui, Icon::Refresh, tr("Refresh branches and counts"), 22.0, false, any && !busy).clicked() {
                            self.load_favorites(false);
                        }
                        // Same as File → Open Repository… (new groups: right-click in the list).
                        if theme::icon_button_sized(ui, Icon::Folder, tr("Open Repository…  (Ctrl+O)"), 22.0, false, true).clicked() {
                            self.choose_folder();
                        }
                        // The open repository: outlined star = not a favourite (click to add),
                        // filled star = a favourite (click to take it out).
                        let fav_now = current.as_ref().is_some_and(|p| self.settings.is_fav_repo(p));
                        let name = current.as_deref().map(repo_name).unwrap_or_default();
                        let tip = match (&current, fav_now) {
                            (None, _) => "Open a repository to add it to Favorites".to_string(),
                            (Some(_), false) => format!("Add the open repository ({name}) to Favorites"),
                            (Some(_), true) => format!("Remove the open repository ({name}) from Favorites"),
                        };
                        let star = theme::icon_button_sized(ui, if fav_now { Icon::Star } else { Icon::StarOutline }, &tip, 22.0, false, current.is_some());
                        if star.clicked() {
                            act = Some(if fav_now { Action::RemoveCurrent } else { Action::AddCurrent });
                        }
                        // Loading indicator before (to the left of) the action buttons.
                        if busy {
                            ui.add_space(2.0);
                            ui.add(egui::Spinner::new().size(14.0)).on_hover_text(tr("Reading branches and counts…"));
                        }
                    });
                });
            });
        let rect = ui.available_rect_before_wrap();
        if self.settings.fav_repos.is_empty() && self.settings.fav_groups.is_empty() {
            let mut u = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(20.0, 30.0))));
            u.vertical_centered(|ui| {
                ui.add_space(40.0);
                theme::paint_icon(ui.painter(), Rect::from_center_size(pos2(ui.max_rect().center().x, ui.cursor().top() + 14.0), vec2(28.0, 28.0)), Icon::StarOutline, theme::TEXT_DIM());
                ui.add_space(38.0);
                ui.label(RichText::new(tr("No favorite repositories yet")).color(theme::TEXT_MID()));
                ui.add_space(6.0);
                ui.label(RichText::new(tr("Add the open repository with the star above\nor in the repository menu.")).color(theme::TEXT_DIM()).size(12.0));
                if current.is_some() {
                    ui.add_space(12.0);
                    if ui.button(tr("Add the Open Repository")).clicked() {
                        act = Some(Action::AddCurrent);
                    }
                }
            });
            self.fav_action(act);
            return;
        }
        let list = rows(&self.settings.fav_repos, &self.settings.fav_groups);
        let dragging_group = egui::DragAndDrop::has_payload_of_type::<GroupDrag>(ui.ctx());
        let dragging = dragging_group || egui::DragAndDrop::has_payload_of_type::<FavDrag>(ui.ctx());
        let mut u = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        u.set_clip_rect(rect);
        egui::ScrollArea::vertical().id_salt("fav_list").auto_shrink([false, false]).show(&mut u, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            ui.add_space(4.0);
            let w = ui.available_width();
            let font = FontId::proportional(13.0);
            let small = FontId::proportional(12.0);
            for row in &list {
                match *row {
                    Row::Group(gi, depth) => {
                        let g = self.settings.fav_groups[gi].clone();
                        let inside = subtree(&self.settings.fav_groups, &g.id);
                        let count = self.settings.fav_repos.iter().filter(|r| inside.contains(&r.group)).count();
                        let (r, resp) = ui.allocate_exact_size(vec2(w, GROUP_H), Sense::click_and_drag());
                        resp.dnd_set_drag_payload(GroupDrag(g.id.clone()));
                        let p = ui.painter();
                        let x = r.left() + INDENT * depth as f32;
                        // Another group over this row: where it would land.
                        let open = !g.collapsed && (count > 0 || inside.len() > 1);
                        let place = ui.input(|i| i.pointer.interact_pos()).map(|m| drop_at(r, m.y, open));
                        let may_drop = |d: &GroupDrag| !subtree(&self.settings.fav_groups, &d.0).contains(&g.id);
                        let group_over = place.filter(|_| resp.dnd_hover_payload::<GroupDrag>().is_some_and(|d| may_drop(&d)));
                        if let Some(at @ (Drop::Before | Drop::After)) = group_over {
                            let y = if at == Drop::Before { r.top() + 0.5 } else { r.bottom() - 0.5 };
                            p.line_segment([pos2(x + 8.0, y), pos2(r.right() - 8.0, y)], Stroke::new(2.0, theme::ACCENT()));
                        }
                        let hover_drop = group_over == Some(Drop::Into) || resp.dnd_hover_payload::<FavDrag>().is_some();
                        if hover_drop {
                            p.rect_filled(r.shrink2(vec2(4.0, 1.0)), 4.0, theme::SELECT_INACTIVE());
                            p.rect_stroke(r.shrink2(vec2(4.0, 1.0)), 4.0, Stroke::new(1.0, theme::ACCENT()), egui::StrokeKind::Inside);
                        } else if resp.hovered() && !dragging {
                            p.rect_filled(r.shrink2(vec2(4.0, 1.0)), 4.0, theme::HOVER());
                        }
                        let cy = r.center().y;
                        let chev = if g.collapsed { Icon::ChevronRight } else { Icon::ChevronDown };
                        theme::paint_icon(p, Rect::from_center_size(pos2(x + 14.0, cy), vec2(11.0, 11.0)), chev, theme::TEXT_MID());
                        theme::paint_icon(p, Rect::from_center_size(pos2(x + 32.0, cy), vec2(15.0, 15.0)), Icon::Folder, theme::TEXT_MID());
                        let t = p.text(pos2(x + 46.0, cy), egui::Align2::LEFT_CENTER, &g.name, font.clone(), theme::TEXT());
                        p.text(pos2(t.right() + 7.0, cy), egui::Align2::LEFT_CENTER, format!("{count}"), small.clone(), theme::TEXT_DIM());
                        // Asking for a payload of the wrong type throws it away: the type comes first.
                        let (repo, moved) = if dragging_group { (None, resp.dnd_release_payload::<GroupDrag>()) } else { (resp.dnd_release_payload::<FavDrag>(), None) };
                        if let Some(d) = repo {
                            act = Some(Action::Move { from: d.0.clone(), group: g.id.clone(), before: None });
                        } else if let Some(d) = moved {
                            act = place.filter(|_| may_drop(&d)).map(|at| match at {
                                Drop::Into => Action::MoveGroup { name: d.0.clone(), parent: g.id.clone() },
                                _ => Action::PlaceGroup { name: d.0.clone(), by: g.id.clone(), after: at == Drop::After },
                            });
                        } else if resp.clicked() {
                            act = Some(Action::Fold(gi));
                        }
                        // Where the group can be moved: not into itself or a group inside it.
                        let inside_names = &inside;
                        let targets: Vec<(String, String)> = self.settings.fav_groups.iter().filter(|x| !inside_names.contains(&x.id)).map(|x| (x.id.clone(), group_path(&self.settings.fav_groups, &x.id))).collect();
                        let at_top = top_level(&self.settings.fav_groups, &g);
                        let beside = level(&self.settings.fav_groups, &g.id);
                        resp.context_menu(|ui| {
                            ui.set_min_width(180.0);
                            if ui.button(tr("New Subgroup…")).clicked() {
                                act = Some(Action::NewGroup(g.id.clone()));
                            }
                            if ui.button(tr("Rename Group…")).clicked() {
                                act = Some(Action::RenameGroup(g.id.clone()));
                            }
                            ui.menu_button(tr("Move to Group"), |ui| {
                                for (name, path) in &targets {
                                    if ui.add_enabled(*name != g.parent, egui::Button::new(path)).clicked() {
                                        act = Some(Action::MoveGroup { name: g.id.clone(), parent: name.clone() });
                                    }
                                }
                                if !targets.is_empty() {
                                    ui.separator();
                                }
                                if ui.add_enabled(!at_top, egui::Button::new(tr("Top Level"))).clicked() {
                                    act = Some(Action::MoveGroup { name: g.id.clone(), parent: String::new() });
                                }
                            });
                            ui.separator();
                            if ui.add_enabled(beside.first() != Some(&gi), egui::Button::new(tr("Move Up"))).clicked() {
                                act = Some(Action::ShiftGroup { name: g.id.clone(), down: false });
                            }
                            if ui.add_enabled(beside.last() != Some(&gi), egui::Button::new(tr("Move Down"))).clicked() {
                                act = Some(Action::ShiftGroup { name: g.id.clone(), down: true });
                            }
                            if !at_top {
                                let up = self.settings.fav_groups.iter().find(|x| x.id == g.parent).map(|x| x.name.clone()).unwrap_or_default();
                                if ui.button(trf("Move Out of {}", &[&up])).on_hover_text(tr("One level up, next to the group it is in now; a group can also be dragged onto any other one")).clicked() {
                                    act = Some(Action::PlaceGroup { name: g.id.clone(), by: g.parent.clone(), after: true });
                                }
                            }
                            if ui.add_enabled(beside.len() > 1, egui::Button::new(tr("Sort Groups by Name"))).on_hover_text(tr("Puts the groups of this level in alphabetical order; drag a group to give it another place")).clicked() {
                                act = Some(Action::SortGroups(g.id.clone()));
                            }
                            ui.separator();
                            if ui.button(tr("Delete Group")).on_hover_text(tr("The repositories and groups in it move to the group above; nothing leaves Favorites")).clicked() {
                                act = Some(Action::DeleteGroup(g.id.clone()));
                            }
                            ui.separator();
                            if ui.button(tr("New Group…")).clicked() {
                                act = Some(Action::NewGroup(String::new()));
                            }
                        });
                    }
                    Row::Repo(ri, depth) => {
                        let in_group = depth > 0;
                        let fav = self.settings.fav_repos[ri].clone();
                        let name = repo_name(&fav.path);
                        let info = self.fav.info.get(&fav.path);
                        let loading = self.fav.loading.contains(&fav.path);
                        let (r, resp) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::click_and_drag());
                        resp.dnd_set_drag_payload(FavDrag(fav.path.clone()));
                        let active = current.as_deref() == Some(fav.path.as_path());
                        let p = ui.painter();
                        let bg = r.shrink2(vec2(4.0, 1.0));
                        if active {
                            p.rect_filled(bg, 5.0, theme::SELECT());
                        } else if resp.hovered() && !dragging {
                            p.rect_filled(bg, 5.0, theme::HOVER());
                        }
                        if resp.dnd_hover_payload::<FavDrag>().is_some_and(|d| d.0 != fav.path) {
                            // Dropped here: it goes before this repository, in its group.
                            p.line_segment([pos2(r.left() + 8.0, r.top() + 0.5), pos2(r.right() - 8.0, r.top() + 0.5)], Stroke::new(2.0, theme::ACCENT()));
                        }
                        let x0 = r.left() + if in_group { 30.0 + INDENT * (depth - 1) as f32 } else { 12.0 };
                        let missing = info.is_some_and(|i| i.missing);
                        paint_avatar(p, Rect::from_min_size(pos2(x0, r.center().y - 13.0), vec2(26.0, 26.0)), &name);
                        let tx = x0 + 36.0;
                        // Right side of the first line: what there is to push / pull, local changes.
                        let mut right = r.right() - 12.0;
                        let y1 = r.top() + 14.0;
                        if let Some(i) = info.filter(|i| !i.missing) {
                            let parts = [
                                (i.ahead > 0, format!("↗{}", i.ahead), theme::GREEN()),
                                (i.behind > 0, format!("↙{}", i.behind), theme::LINK()),
                            ];
                            for (show, t, c) in parts.iter() {
                                if *show {
                                    let g = p.text(pos2(right, y1), egui::Align2::RIGHT_CENTER, t, small.clone(), *c);
                                    right = g.left() - 6.0;
                                }
                            }
                            if i.changes > 0 {
                                p.circle_filled(pos2(right - 3.0, y1), 3.5, theme::BLUE_FILE());
                                right -= 13.0;
                            }
                            if i.fetch_error.is_some() || matches!(i.update, Some(Err(_))) {
                                let g = p.text(pos2(right, y1), egui::Align2::RIGHT_CENTER, "!", FontId::proportional(13.0), theme::UNVERSIONED());
                                right = g.left() - 6.0;
                            }
                        }
                        let name_col = if missing { theme::TEXT_DIM() } else { theme::TEXT() };
                        theme::paint_clipped(p, pos2(tx, y1), &name, font.clone(), name_col, right - tx - 4.0);
                        // Second line: the branch.
                        let y2 = r.top() + 31.0;
                        match info {
                            Some(i) if i.missing => {
                                p.text(pos2(tx, y2), egui::Align2::LEFT_CENTER, tr("Folder not found"), small.clone(), theme::RED());
                            }
                            Some(i) => {
                                theme::paint_icon(p, Rect::from_center_size(pos2(tx + 5.0, y2), vec2(12.0, 12.0)), Icon::Branch, theme::TEXT_DIM());
                                let (t, c) = match &i.branch {
                                    Some(b) => (b.clone(), if active { theme::TEXT() } else { theme::TEXT_MID() }),
                                    None => (format!("{} (detached)", i.head), theme::TEXT_DIM()),
                                };
                                theme::paint_clipped(p, pos2(tx + 14.0, y2), &t, small.clone(), c, r.right() - tx - 26.0);
                            }
                            None => {
                                let t = if loading { "Loading…" } else { "" };
                                p.text(pos2(tx, y2), egui::Align2::LEFT_CENTER, t, small.clone(), theme::TEXT_DIM());
                            }
                        }
                        let tip = {
                            let mut t = fav.path.display().to_string();
                            if let Some(i) = info {
                                if i.missing {
                                    t += "\nThe folder is not there or is not a Git repository.";
                                } else {
                                    if let Some(b) = &i.branch {
                                        t += &format!("\nBranch: {b}");
                                    }
                                    match &i.upstream {
                                        Some(u) if i.ahead == 0 && i.behind == 0 => t += &format!("\nUp to date with {u} (as of the last fetch)"),
                                        Some(u) => t += &format!("\n{} to push, {} to pull ({u}, as of the last fetch)", commits(i.ahead), commits(i.behind)),
                                        None => t += "\nThe branch is not on the server yet",
                                    }
                                    if i.changes > 0 {
                                        t += &format!("\n{} changed file{} not committed", i.changes, if i.changes == 1 { "" } else { "s" });
                                    }
                                    if let Some(e) = &i.fetch_error {
                                        t += &format!("\nFetch failed: {e}");
                                    }
                                    match &i.update {
                                        Some(Ok(n)) if *n > 0 => t += &format!("\nUpdate All moved the branch forward by {}", commits(*n)),
                                        Some(Err(e)) => t += &format!("\nUpdate All left it as it is: {e}"),
                                        _ => {}
                                    }
                                }
                            }
                            t
                        };
                        let resp = if dragging { resp } else { resp.on_hover_text(tip) };
                        if let Some(d) = resp.dnd_release_payload::<FavDrag>() {
                            let group = if in_group { fav.group.clone() } else { String::new() };
                            act = Some(Action::Move { from: d.0.clone(), group, before: Some(fav.path.clone()) });
                        } else if resp.double_clicked() {
                            act = Some(Action::Keep(fav.path.clone()));
                        } else if resp.clicked() && !active {
                            act = Some(Action::Preview(fav.path.clone()));
                        }
                        let groups: Vec<(String, String)> = self.settings.fav_groups.iter().map(|g| (g.id.clone(), group_path(&self.settings.fav_groups, &g.id))).collect();
                        resp.context_menu(|ui| {
                            ui.set_min_width(200.0);
                            if ui.add_enabled(!active && !missing, egui::Button::new(tr("Open"))).clicked() {
                                act = Some(Action::Open(fav.path.clone()));
                            }
                            if ui.add_enabled(!missing, egui::Button::new(tr("Open in File Manager"))).clicked() {
                                act = Some(Action::Reveal(fav.path.clone()));
                            }
                            ui.separator();
                            // Only a branch that follows one of a server has something to pull.
                            let can_pull = info.is_some_and(|i| !i.missing && i.branch.is_some() && i.upstream.is_some());
                            let pull_tip = match info {
                                Some(i) if i.branch.is_none() => tr("No branch is checked out"),
                                Some(i) if i.upstream.is_none() => tr("The branch follows no branch of a server"),
                                _ => tr("Bring the new commits of the branch it follows into the current branch (git pull)"),
                            };
                            if ui.add_enabled(can_pull, egui::Button::new(tr("Pull"))).on_hover_text(pull_tip).on_disabled_hover_text(pull_tip).clicked() {
                                act = Some(Action::Pull(fav.path.clone()));
                            }
                            ui.separator();
                            ui.menu_button(tr("Move to Group"), |ui| {
                                for (g, path) in &groups {
                                    if ui.add_enabled(*g != fav.group, egui::Button::new(path)).clicked() {
                                        act = Some(Action::Move { from: fav.path.clone(), group: g.clone(), before: None });
                                    }
                                }
                                if !groups.is_empty() {
                                    ui.separator();
                                }
                                if ui.add_enabled(in_group, egui::Button::new(tr("No Group"))).clicked() {
                                    act = Some(Action::Move { from: fav.path.clone(), group: String::new(), before: None });
                                }
                                if ui.button(tr("New Group…")).clicked() {
                                    act = Some(Action::NewGroup(String::new()));
                                }
                            });
                            if ui.button(tr("Remove from Favorites")).clicked() {
                                act = Some(Action::Remove(fav.path.clone()));
                            }
                        });
                    }
                }
            }
            // The free space below: drop a repository here to take it out of its group.
            let rest = ui.available_height().max(40.0);
            let (r, resp) = ui.allocate_exact_size(vec2(w, rest), Sense::click());
            if dragging {
                let hover = resp.dnd_hover_payload::<FavDrag>().is_some() || resp.dnd_hover_payload::<GroupDrag>().is_some();
                let hint = if dragging_group { tr("Drop here to put the group last") } else { tr("Drop here to take it out of the group") };
                let zone = Rect::from_min_size(r.min + vec2(8.0, 6.0), vec2(r.width() - 16.0, 34.0));
                ui.painter().rect_stroke(zone, 5.0, Stroke::new(1.0, if hover { theme::ACCENT() } else { theme::BORDER() }), egui::StrokeKind::Inside);
                ui.painter().text(zone.center(), egui::Align2::CENTER_CENTER, hint, FontId::proportional(12.0), if hover { theme::TEXT() } else { theme::TEXT_DIM() });
            }
            if dragging_group {
                if let Some(d) = resp.dnd_release_payload::<GroupDrag>() {
                    act = Some(Action::GroupToEnd(d.0.clone()));
                }
            } else if let Some(d) = resp.dnd_release_payload::<FavDrag>() {
                act = Some(Action::Move { from: d.0.clone(), group: String::new(), before: None });
            }
            resp.context_menu(|ui| {
                if ui.button(tr("New Group…")).clicked() {
                    act = Some(Action::NewGroup(String::new()));
                }
                if ui.add_enabled(level(&self.settings.fav_groups, "").len() > 1, egui::Button::new(tr("Sort Groups by Name"))).clicked() {
                    act = Some(Action::SortGroups(String::new()));
                }
                if ui.add_enabled(current.as_ref().is_some_and(|p| !self.settings.is_fav_repo(p)), egui::Button::new(tr("Add the Open Repository"))).clicked() {
                    act = Some(Action::AddCurrent);
                }
            });
        });
        self.fav_action(act);
    }

    /// Hide After Choosing: hide the panel `wait` seconds after a repository was chosen in it.
    fn hide_favorites_after_choice(&mut self, wait: f64) {
        if self.settings.fav_stay_open {
            return;
        }
        if wait <= 0.0 {
            self.fav.hide_at = None;
            self.show_favorites = false;
        } else {
            self.fav.hide_at = Some(self.ctx.input(|i| i.time) + wait);
        }
    }

    fn fav_action(&mut self, act: Option<Action>) {
        let Some(act) = act else { return };
        match act {
            Action::Open(p) => {
                self.open(&p);
                self.keep_repo_tab(&p);
                self.refresh_favorite(&p);
                self.hide_favorites_after_choice(0.0);
            }
            Action::Preview(p) => {
                self.open_preview(&p);
                self.refresh_favorite(&p);
                self.hide_favorites_after_choice(DOUBLE_CLICK_WAIT);
            }
            Action::Keep(p) => {
                // The first click of the double-click has opened it already.
                if self.repo.as_ref().is_none_or(|r| !crate::git::same_dir(&r.path, &p)) {
                    self.open_preview(&p);
                }
                self.keep_repo_tab(&p);
                self.hide_favorites_after_choice(0.0);
            }
            Action::Reveal(p) => crate::chrome::open_in_file_manager(&p),
            Action::Pull(p) => {
                let branch = self.fav.info.get(&p).and_then(|i| i.branch.clone()).unwrap_or_default();
                let title = trf("Pull {}", &[&format!("{} ({branch})", repo_name(&p))]);
                let job = crate::app::Job::one(&title, &["pull", "--no-edit"]);
                if self.repo.as_ref().is_some_and(|r| crate::git::same_dir(&r.path, &p)) {
                    // The open repository: an ordinary job, with Undo and the windows for
                    // local changes in the way and branches that have diverged.
                    self.run_job(job);
                } else {
                    // Another repository: its row is read again when the job is over.
                    self.run_job(job.in_dir(&p));
                }
            }
            Action::Remove(p) => {
                self.settings.fav_repos.retain(|r| r.path != p);
                self.save_settings();
            }
            Action::Move { from, group, before } => {
                move_repo(&mut self.settings.fav_repos, &from, &group, before.as_deref());
                self.unfold_fav_group(&group);
                self.save_settings();
            }
            Action::Fold(gi) => {
                if let Some(g) = self.settings.fav_groups.get_mut(gi) {
                    g.collapsed = !g.collapsed;
                }
                self.save_settings();
            }
            Action::RenameGroup(id) => {
                let name = self.settings.fav_groups.iter().find(|g| g.id == id).map(|g| g.name.clone()).unwrap_or_default();
                self.dialog = Some(Dialog::FavGroup { old: Some(id), name, parent: String::new() });
            }
            Action::DeleteGroup(name) => {
                delete_group(&mut self.settings.fav_groups, &mut self.settings.fav_repos, &name);
                self.save_settings();
            }
            Action::NewGroup(parent) => self.dialog = Some(Dialog::FavGroup { old: None, name: String::new(), parent }),
            Action::MoveGroup { name, parent } => {
                if move_group(&mut self.settings.fav_groups, &name, &parent) {
                    self.unfold_fav_group(&parent);
                    self.save_settings();
                }
            }
            Action::PlaceGroup { name, by, after } => {
                if place_group(&mut self.settings.fav_groups, &name, &by, after) {
                    self.save_settings();
                }
            }
            Action::GroupToEnd(name) => {
                let last = level(&self.settings.fav_groups, "").last().map(|&i| self.settings.fav_groups[i].id.clone());
                if last.is_some_and(|by| place_group(&mut self.settings.fav_groups, &name, &by, true)) {
                    self.save_settings();
                }
            }
            Action::ShiftGroup { name, down } => {
                if shift_group(&mut self.settings.fav_groups, &name, down) {
                    self.save_settings();
                }
            }
            Action::SortGroups(id) => {
                sort_groups(&mut self.settings.fav_groups, &id);
                self.save_settings();
            }
            Action::AddCurrent => self.add_current_to_favorites(),
            Action::RemoveCurrent => {
                if let Some(p) = self.repo.as_ref().map(|r| r.path.clone()) {
                    self.settings.fav_repos.retain(|r| r.path != p);
                    self.save_settings();
                }
            }
        }
    }

    /// Open group `name` (an id) and the groups it sits in, so what was put there can be seen.
    fn unfold_fav_group(&mut self, name: &str) {
        let mut at = name.to_string();
        let mut seen = HashSet::new();
        while !at.is_empty() && seen.insert(at.clone()) {
            let Some(g) = self.settings.fav_groups.iter_mut().find(|g| g.id == at) else { break };
            g.collapsed = false;
            at = g.parent.clone();
        }
    }

    /// Screenshot helper: a few favourites in a group, read synchronously.
    pub fn demo_favorites(&mut self, paths: &[PathBuf]) {
        self.settings.fav_groups = vec![
            FavGroup { id: "Work".into(), name: "Work".into(), collapsed: false, parent: String::new() },
            FavGroup { id: "Services".into(), name: "Services".into(), collapsed: false, parent: "Work".into() },
            FavGroup { id: "Archive".into(), name: "Archive".into(), collapsed: true, parent: String::new() },
        ];
        self.settings.fav_repos = paths
            .iter()
            .enumerate()
            .map(|(i, p)| FavRepo { path: p.clone(), group: match i { 0 => "Services".into(), 1 => String::new(), _ => "Work".into() } })
            .collect();
        self.settings.fav_repos.push(FavRepo { path: PathBuf::from("/tmp/refbraid-demo/old-prototype"), group: String::new() });
        for p in self.settings.fav_repos.iter().map(|r| r.path.clone()).collect::<Vec<_>>() {
            let i = read_info(&p);
            self.fav.info.insert(p, i);
        }
        self.fav.loaded_at = Some(Instant::now());
        self.show_favorites = true;
    }
}

impl App {
    /// Screenshot helper: the favourites still loading (the spinner in the header stays on).
    pub fn demo_favorites_loading(&mut self) {
        self.fav.loading.extend(self.settings.fav_repos.iter().map(|r| r.path.clone()));
    }
}

fn commits(n: usize) -> String {
    format!("{n} commit{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fav(p: &str, g: &str) -> FavRepo {
        FavRepo { path: PathBuf::from(p), group: g.into() }
    }

    #[test]
    fn groups_come_first_and_fold() {
        let repos = vec![fav("/a", ""), fav("/b", "Work"), fav("/c", "Gone"), fav("/d", "Work")];
        let mut groups = vec![group("Work", "")];
        assert_eq!(rows(&repos, &groups), vec![Row::Group(0, 0), Row::Repo(1, 1), Row::Repo(3, 1), Row::Repo(0, 0), Row::Repo(2, 0)]);
        groups[0].collapsed = true;
        assert_eq!(rows(&repos, &groups), vec![Row::Group(0, 0), Row::Repo(0, 0), Row::Repo(2, 0)]);
    }

    fn group(name: &str, parent: &str) -> FavGroup {
        FavGroup { id: name.into(), name: name.into(), collapsed: false, parent: parent.into() }
    }

    #[test]
    fn groups_may_have_the_same_name() {
        // "stage" in two groups: told apart by the id, shown by the name.
        let mut groups = vec![group("Donor", ""), group("Blood", "")];
        for parent in ["Donor", "Blood"] {
            let id = new_group_id(&groups);
            groups.push(FavGroup { id, name: "stage".into(), collapsed: false, parent: parent.into() });
        }
        assert_eq!((groups[2].id.as_str(), groups[3].id.as_str()), ("#1", "#2"));
        let repos = vec![fav("/a", "#1"), fav("/b", "#2")];
        assert_eq!(rows(&repos, &groups), vec![Row::Group(0, 0), Row::Group(2, 1), Row::Repo(0, 2), Row::Group(1, 0), Row::Group(3, 1), Row::Repo(1, 2)]);
        assert_eq!((group_path(&groups, "#1"), group_path(&groups, "#2")), ("Donor / stage".to_string(), "Blood / stage".to_string()));
        // Deleting one leaves the other where it is.
        let mut repos = repos;
        delete_group(&mut groups, &mut repos, "#1");
        assert_eq!((repos[0].group.as_str(), repos[1].group.as_str()), ("Donor", "#2"));
        // Written and read back: the ids stay; a line of an older version takes its name as the id.
        let back: Vec<FavGroup> = groups.iter().map(|g| FavGroup::from_line(&g.line())).chain([FavGroup::from_line("Old\t1")]).collect();
        assert_eq!(back.iter().map(|g| (g.id.as_str(), g.name.as_str(), g.parent.as_str(), g.collapsed)).collect::<Vec<_>>(), [("Donor", "Donor", "", false), ("Blood", "Blood", "", false), ("#2", "stage", "Blood", false), ("Old", "Old", "", true)]);
    }

    #[test]
    fn subgroups_sit_inside_their_group() {
        // A subgroup listed before its group still comes under it, before the repositories.
        let repos = vec![fav("/a", "Api"), fav("/b", "Work"), fav("/c", "")];
        let mut groups = vec![group("Api", "Work"), group("Work", ""), group("Old", "Gone")];
        assert_eq!(rows(&repos, &groups), vec![Row::Group(1, 0), Row::Group(0, 1), Row::Repo(0, 2), Row::Repo(1, 1), Row::Group(2, 0), Row::Repo(2, 0)]);
        // A folded group hides its subgroups too.
        groups[1].collapsed = true;
        assert_eq!(rows(&repos, &groups), vec![Row::Group(1, 0), Row::Group(2, 0), Row::Repo(2, 0)]);
        assert_eq!(group_path(&groups, "Api"), "Work / Api");
        // Not into itself or into a group inside it.
        assert!(!move_group(&mut groups, "Work", "Api"));
        assert!(!move_group(&mut groups, "Work", "Work"));
        assert!(move_group(&mut groups, "Old", "Api"));
        assert_eq!(group_path(&groups, "Old"), "Work / Api / Old");
        // Groups pointing at each other in a circle are still shown, once each.
        let circle = vec![group("X", "Y"), group("Y", "X")];
        assert_eq!(rows(&[], &circle), vec![Row::Group(0, 0), Row::Group(1, 1)]);
        // Deleting a group moves what is in it one level up.
        let mut repos = repos;
        delete_group(&mut groups, &mut repos, "Api");
        assert_eq!(repos[0].group, "Work");
        assert_eq!(groups.iter().find(|g| g.name == "Old").unwrap().parent, "Work");
        delete_group(&mut groups, &mut repos, "Work");
        assert_eq!((repos[0].group.as_str(), repos[1].group.as_str()), ("", ""));
        assert_eq!(groups.iter().find(|g| g.name == "Old").unwrap().parent, "");
    }

    #[test]
    fn groups_take_the_order_given() {
        let ids = |g: &[FavGroup]| rows(&[], g).iter().map(|r| if let Row::Group(i, d) = r { format!("{d}{}", g[*i].id) } else { String::new() }).collect::<Vec<_>>().join(" ");
        let mut g = vec![group("sms", ""), group("b", "Work"), group("Work", ""), group("a", "Work"), group("Blood", "")];
        assert_eq!(ids(&g), "0sms 0Work 1b 1a 0Blood");
        // Up and down among the groups of the same level only; the ends stay where they are.
        assert!(shift_group(&mut g, "Blood", false));
        assert_eq!(ids(&g), "0sms 0Blood 0Work 1b 1a");
        assert!(shift_group(&mut g, "b", true));
        assert_eq!(ids(&g), "0sms 0Blood 0Work 1a 1b");
        assert!(!shift_group(&mut g, "sms", false) && !shift_group(&mut g, "b", true) && !shift_group(&mut g, "gone", true));
        // Next to a group of another level: the group goes to that level.
        assert!(place_group(&mut g, "sms", "b", false));
        assert_eq!(ids(&g), "0Blood 0Work 1a 1sms 1b");
        assert!(place_group(&mut g, "a", "Work", true));
        assert_eq!(ids(&g), "0Blood 0Work 1sms 1b 0a");
        // Not next to itself or to a group inside it.
        assert!(!place_group(&mut g, "Work", "Work", true) && !place_group(&mut g, "Work", "sms", true));
        assert_eq!(ids(&g), "0Blood 0Work 1sms 1b 0a");
        // By name, whatever the case, one level at a time.
        sort_groups(&mut g, "");
        assert_eq!(ids(&g), "0a 0Blood 0Work 1sms 1b");
        sort_groups(&mut g, "b");
        assert_eq!(ids(&g), "0a 0Blood 0Work 1b 1sms");
    }

    #[test]
    fn a_dragged_group_lands_by_the_height_of_the_pointer() {
        let r = Rect::from_min_size(pos2(0.0, 100.0), vec2(200.0, 26.0));
        assert_eq!((drop_at(r, 102.0, false), drop_at(r, 113.0, false), drop_at(r, 124.0, false)), (Drop::Before, Drop::Into, Drop::After));
        assert_eq!((drop_at(r, 102.0, true), drop_at(r, 124.0, true)), (Drop::Before, Drop::Into));
    }

    #[test]
    fn groups_are_dragged_in_the_panel() {
        let t = crate::testrepo::TestRepo::new("favdrag");
        t.commit_file("a.txt", "a\n", "First");
        let mut w = crate::testrepo::Window::new();
        let mut app = App::new(&w.ctx, Some(t.dir.clone()), Some(t.dir.join("no-screenshot.png")));
        app.settings.fav_repos.clear();
        app.settings.fav_groups = ["Qdonor", "Qblood", "Qsms"].map(|n| group(n, "")).to_vec();
        for g in &mut app.settings.fav_groups {
            g.collapsed = true;
        }
        app.show_favorites = true;
        w.frames(&mut app, 3);
        // From the middle of one row to a place on another (or below them all).
        let drag = |app: &mut App, w: &mut crate::testrepo::Window, from: &str, to: &str, dy: f32| {
            let a = w.find(from).expect("the group's row").center();
            let b = w.find(to).expect("the other row").center() + vec2(0.0, dy);
            w.button(app, a, true);
            for k in 1..=4 {
                w.frame(app, vec![egui::Event::PointerMoved(a + (b - a) * (k as f32 / 4.0))]);
            }
            w.button(app, b, false);
            w.frames(app, 2);
        };
        let order = |app: &App| app.settings.fav_groups.iter().map(|g| format!("{}<{}", g.id, g.parent)).collect::<Vec<_>>().join(" ");
        drag(&mut app, &mut w, "Qsms", "Qdonor", -10.0);
        assert_eq!(order(&app), "Qsms< Qdonor< Qblood<");
        drag(&mut app, &mut w, "Qsms", "Qdonor", 10.0);
        assert_eq!(order(&app), "Qdonor< Qsms< Qblood<");
        drag(&mut app, &mut w, "Qdonor", "Qblood", 60.0);
        assert_eq!(order(&app), "Qsms< Qblood< Qdonor<");
        drag(&mut app, &mut w, "Qsms", "Qblood", 0.0);
        assert_eq!(order(&app), "Qsms<Qblood Qblood< Qdonor<");
        // A group two levels down, dragged onto the group at the top: it goes out of its parent.
        app.settings.fav_groups = vec![group("Qinfo", ""), group("Qmodules", "Qinfo"), group("Qpackages", "Qmodules"), group("Qdonor", "")];
        w.frames(&mut app, 2);
        drag(&mut app, &mut w, "Qpackages", "Qinfo", 0.0);
        assert_eq!(order(&app), "Qinfo< Qmodules<Qinfo Qpackages<Qinfo Qdonor<");
        // The same from the menu: "Move Out of Qmodules".
        app.settings.fav_groups[2].parent = "Qmodules".into();
        w.frames(&mut app, 2);
        let at = w.find("Qpackages").unwrap().center();
        for pressed in [true, false] {
            w.frame(&mut app, vec![egui::Event::PointerMoved(at), egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() }]);
        }
        w.frames(&mut app, 3);
        let item = w.find(&trf("Move Out of {}", &[&"Qmodules"])).expect("the menu line").center();
        w.button(&mut app, item, true);
        w.button(&mut app, item, false);
        w.frames(&mut app, 3);
        assert_eq!(order(&app), "Qinfo< Qmodules<Qinfo Qpackages<Qinfo Qdonor<");
        app.settings.fav_groups[3].collapsed = true;
        w.frames(&mut app, 2);
        // A click still folds and unfolds.
        let was = app.settings.fav_groups[3].collapsed;
        let at = w.find("Qdonor").unwrap().center();
        w.button(&mut app, at, true);
        w.button(&mut app, at, false);
        assert_ne!(app.settings.fav_groups[3].collapsed, was);
    }

    #[test]
    fn moves_between_groups() {
        let mut list = vec![fav("/a", ""), fav("/b", "Work"), fav("/c", "Work")];
        move_repo(&mut list, Path::new("/a"), "Work", Some(Path::new("/c")));
        assert_eq!(list, vec![fav("/b", "Work"), fav("/a", "Work"), fav("/c", "Work")]);
        move_repo(&mut list, Path::new("/c"), "", None);
        assert_eq!(list, vec![fav("/b", "Work"), fav("/a", "Work"), fav("/c", "")]);
    }

    #[test]
    fn pulls_quietly_only_what_is_a_plain_fast_forward() {
        use crate::testrepo::TestRepo;
        // The "server", and a clone of it for every case.
        let server = TestRepo::new("fav-server");
        server.commit_file("a.txt", "one\n", "First");
        server.commit_file("b.txt", "b\n", "Second");
        let main = server.branch();
        let clone = |tag: &str| {
            let r = TestRepo::folder(tag);
            let url = server.dir.display().to_string().replace('\\', "/");
            assert!(git::run(&r.dir, &["clone", "-q", &url, "."]).ok);
            r.identity();
            r
        };
        let (behind, dirty, blocked, own, detached, lone) = (clone("fav-behind"), clone("fav-dirty"), clone("fav-blocked"), clone("fav-own"), clone("fav-detached"), clone("fav-lone"));
        // Changes made before the news arrive: one beside them, one in their way, a commit of its own.
        dirty.write("local.txt", "mine\n");
        dirty.write("b.txt", "b\nmine, not committed\n");
        blocked.write("a.txt", "one\nmine, not committed\n");
        own.commit_file("own.txt", "x\n", "A commit of my own");
        detached.git(&["checkout", "-q", "--detach"]);
        lone.git(&["checkout", "-q", "-b", "lone"]);
        // Two new commits on the server, both in a.txt.
        server.commit_file("a.txt", "one\ntwo\n", "Third");
        server.commit_file("a.txt", "one\ntwo\nthree\n", "Fourth");
        let top = server.head();
        for r in [&behind, &dirty, &blocked, &own, &detached, &lone] {
            assert_eq!(fetch_quietly(&r.dir), None);
        }
        // Behind by two: moved forward, and nothing left to pull.
        assert_eq!(pull_quietly(&behind.dir), Ok(2));
        assert_eq!(behind.head(), top);
        assert_eq!(pull_quietly(&behind.dir), Ok(0));
        // Local changes that the new commits don't touch stay where they are.
        assert_eq!(pull_quietly(&dirty.dir), Ok(2));
        assert_eq!((dirty.head(), dirty.read("b.txt"), dirty.read("local.txt")), (top.clone(), "b\nmine, not committed\n".to_string(), "mine\n".to_string()));
        // Changes in the way: git refuses, and the branch and the file are as they were.
        let before = blocked.head();
        let why = pull_quietly(&blocked.dir).unwrap_err();
        assert!(why.to_lowercase().contains("local changes") || why.to_lowercase().contains("overwritten"), "{why}");
        assert_eq!((blocked.head(), blocked.read("a.txt")), (before, "one\nmine, not committed\n".to_string()));
        // A commit of its own: no merge is made for the user.
        let before = own.head();
        assert_eq!(pull_quietly(&own.dir), Err("the branch has commits of its own (1 to push, 2 to pull): pull it yourself".into()));
        assert_eq!((own.head(), own.subjects("HEAD").len()), (before, 3));
        assert_eq!(pull_quietly(&detached.dir), Err("no branch is checked out".into()));
        assert_eq!(pull_quietly(&lone.dir), Err("the branch follows no branch of a server".into()));
        // An operation in progress is not walked into.
        let busy = clone("fav-busy");
        busy.git(&["reset", "-q", "--hard", "HEAD~1"]);
        std::fs::write(busy.dir.join(".git/MERGE_HEAD"), format!("{top}\n")).unwrap();
        assert_eq!(pull_quietly(&busy.dir), Err("a merge, a rebase or a bisect is in progress".into()));
        let _ = main;
    }

    #[test]
    fn hides_after_a_repository_is_chosen() {
        use crate::testrepo::TestRepo;
        let (a, b) = (TestRepo::new("favhide-a"), TestRepo::new("favhide-b"));
        a.commit_file("a.txt", "a\n", "A");
        b.commit_file("b.txt", "b\n", "B");
        let mut app = a.app();
        // On by default: Open hides the panel at once.
        app.show_favorites = true;
        app.fav_action(Some(Action::Open(b.dir.clone())));
        assert!(!app.show_favorites);
        // A single click waits for a possible second one first.
        app.show_favorites = true;
        app.fav_action(Some(Action::Preview(a.dir.clone())));
        assert!(app.show_favorites && app.fav.hide_at.is_some());
        app.fav_action(Some(Action::Keep(a.dir.clone())));
        assert!(!app.show_favorites && app.fav.hide_at.is_none());
        // Switched off: it stays.
        app.settings.fav_stay_open = true;
        app.show_favorites = true;
        app.fav_action(Some(Action::Open(b.dir.clone())));
        assert!(app.show_favorites);
    }

    #[test]
    fn pulls_a_favourite_that_is_not_open() {
        use crate::testrepo::{TestRepo, settle};
        let server = TestRepo::new("favpull-server");
        server.commit_file("a.txt", "one\n", "First");
        let url = server.dir.display().to_string().replace('\\', "/");
        let clone = |tag: &str| {
            let r = TestRepo::folder(tag);
            assert!(git::run(&r.dir, &["clone", "-q", &url, "."]).ok);
            r.identity();
            r.git(&["config", "pull.rebase", "false"]);
            r
        };
        let (fav, diverged) = (clone("favpull-fav"), clone("favpull-div"));
        // Fast-forward only, whatever the global settings say: the pull of diverged branches fails.
        diverged.git(&["config", "pull.ff", "only"]);
        diverged.commit_file("own.txt", "x\n", "Own");
        server.commit_file("a.txt", "one\ntwo\n", "Second");
        let open = TestRepo::new("favpull-open");
        open.commit_file("o.txt", "o\n", "Open");
        let open_head = open.head();
        let mut app = open.app();
        for r in [&fav, &diverged] {
            app.settings.fav_repos.push(FavRepo { path: r.dir.clone(), group: String::new() });
            app.fav.info.insert(r.dir.clone(), read_info(&r.dir));
        }
        // Pulled where it is; the open repository stays as it was.
        app.fav_action(Some(Action::Pull(fav.dir.clone())));
        settle(&mut app);
        assert_eq!((fav.head(), open.head()), (server.head(), open_head.clone()));
        // Branches that diverged: the pull fails, and no window offers to retry it in the open repository.
        let before = diverged.head();
        app.fav_action(Some(Action::Pull(diverged.dir.clone())));
        settle(&mut app);
        assert!(!matches!(app.dialog, Some(Dialog::DivergentPull { .. } | Dialog::CheckoutProblem { .. })));
        assert_eq!((diverged.head(), open.head()), (before, open_head));
    }

    #[test]
    fn reads_branch_and_counts() {
        let dir = std::env::temp_dir().join(format!("ge-fav-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let who = [("GIT_AUTHOR_NAME", "T"), ("GIT_AUTHOR_EMAIL", "t@e"), ("GIT_COMMITTER_NAME", "T"), ("GIT_COMMITTER_EMAIL", "t@e")];
        let g = |args: &[&str]| assert!(git::run_env(&dir, &who, args).ok, "{args:?}");
        g(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("f.txt"), "1\n").unwrap();
        g(&["add", "f.txt"]);
        g(&["commit", "-qm", "one"]);
        g(&["branch", "base"]);
        g(&["branch", "--set-upstream-to=base"]);
        std::fs::write(dir.join("f.txt"), "2\n").unwrap();
        g(&["commit", "-qam", "two"]);
        std::fs::write(dir.join("f.txt"), "3\n").unwrap();
        let i = read_info(&dir);
        assert_eq!(i.branch.as_deref(), Some("main"));
        assert_eq!((i.ahead, i.behind, i.changes), (1, 0, 1));
        assert!(read_info(&dir.join("nope")).missing);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
