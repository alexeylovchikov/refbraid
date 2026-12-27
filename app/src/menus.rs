//! The main menus (File, Git, View, Help) as data: what they hold now and what each line does.
//! On Linux and Windows they are drawn in the title bar; on macOS the same lines are given to
//! the menu bar of the system (`mac_menu.rs`).

use crate::app::{App, CommitTab, Dialog, Job, Tab};
use crate::git::{self, RefKind};
use crate::i18n::{tr, trf};
use eframe::egui::{self, Ui};
use std::path::PathBuf;

/// The menus are in the menu bar of the system, not in the window.
pub const NATIVE: bool = cfg!(target_os = "macos");

/// What a line of a menu does.
#[derive(Clone, PartialEq, Debug)]
pub enum Cmd {
    Open,
    Clone,
    NewRepository,
    OpenRecent(PathBuf),
    Settings,
    Integrate,
    CloseRepository,
    Exit,
    Undo,
    Commit,
    Push,
    Pull,
    Fetch,
    NewBranch,
    NewTag,
    Reflog,
    Checkout,
    Bisect,
    Stash,
    Unstash,
    CreatePatch,
    ApplyPatch,
    Clean,
    LfsPull,
    LfsFetch,
    LfsFetchAll,
    LfsPatterns,
    NewRequest,
    Submodules,
    GitConfig,
    Continue(git::Operation),
    Abort(git::Operation),
    ShowFavorites,
    ShowCommit,
    ShowBranches,
    ShowDetails,
    Log,
    Console,
    Refresh,
    Palette,
    Shortcuts,
    Changelog,
    Update,
    Sample,
    ConflictExample,
    About,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Line {
    pub title: String,
    /// The shortcut as the keymap writes it ("Ctrl+Shift+K"; "" = none).
    pub key: String,
    pub cmd: Cmd,
    pub enabled: bool,
    /// A line that is switched on and off, and whether it is on.
    pub check: Option<bool>,
    /// The hint, also of a line that can't be chosen now.
    pub tip: String,
}

impl Line {
    fn tip(mut self, tip: &str) -> Line {
        self.tip = tip.to_string();
        self
    }
    fn enabled(mut self, on: bool) -> Line {
        self.enabled = on;
        self
    }
    fn check(mut self, on: bool) -> Line {
        self.check = Some(on);
        self
    }
}

impl From<Line> for Node {
    fn from(l: Line) -> Node {
        Node::Line(l)
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Node {
    Line(Line),
    Menu { title: String, enabled: bool, nodes: Vec<Node> },
    /// The submenu of the recent repositories (in the window it is a list of its own look).
    Recent { title: String, repos: Vec<PathBuf> },
    Separator,
}

fn line(title: impl Into<String>, cmd: Cmd) -> Line {
    Line { title: title.into(), key: String::new(), cmd, enabled: true, check: None, tip: String::new() }
}

fn menu(title: &str, enabled: bool, nodes: Vec<Node>) -> Node {
    Node::Menu { title: title.to_string(), enabled, nodes }
}

impl App {
    /// A line with the name and the shortcut of an action of the keymap.
    pub fn key_line(&self, id: &str, cmd: Cmd) -> Line {
        let name = crate::keymap::action(id).map(|a| tr(a.name)).unwrap_or(id);
        Line { key: crate::keymap::binding(&self.settings.keys, id), ..line(name, cmd) }
    }

    /// The four main menus as they are now.
    pub fn main_menus(&self) -> Vec<Node> {
        vec![
            menu(tr("File"), true, self.file_menu()),
            menu(tr("Git"), self.repo.is_some(), self.git_menu()),
            menu(tr("View"), true, self.view_menu()),
            menu(tr("Help"), true, self.help_menu()),
        ]
    }

    fn file_menu(&self) -> Vec<Node> {
        let mut v: Vec<Node> = vec![
            self.key_line("open", Cmd::Open).into(),
            line(tr("Clone…"), Cmd::Clone).tip(tr("Download a repository from a server (or copy one from a folder) and open it")).into(),
            line(tr("New Repository…"), Cmd::NewRepository).tip(tr("Make a folder a Git repository (git init) and open it")).into(),
            Node::Recent { title: tr("Recent Repositories").to_string(), repos: self.settings.recent.clone() },
        ];
        // A Mac has Settings and Quit in the menu with the program's name.
        if !NATIVE {
            v.push(self.key_line("settings", Cmd::Settings).into());
        }
        v.push(Node::Separator);
        if crate::integrate::SUPPORTED {
            let label = match (cfg!(windows), crate::integrate::installed()) {
                (true, true) => "Update \"Open in RefBraid\" in Explorer",
                (true, false) => "Add \"Open in RefBraid\" to Explorer",
                (false, true) => "Update \"Open With\" in Files (Nautilus)",
                (false, false) => "Add to Files (Nautilus) \"Open With\"",
            };
            v.push(line(label, Cmd::Integrate).into());
            v.push(Node::Separator);
        }
        v.push(line(tr("Close Repository"), Cmd::CloseRepository).enabled(!NATIVE || self.repo.is_some()).into());
        if !NATIVE {
            v.push(line(tr("Exit"), Cmd::Exit).into());
        }
        v
    }

    fn git_menu(&self) -> Vec<Node> {
        let open = self.repo.is_some();
        // Undo of the last action (commit, reset, merge, checkout, deleted branch, dropped stash…).
        let undo = match (&self.undo, &self.undo_note) {
            (Some(rec), _) => Line { title: format!("{} {}…", tr(if rec.redo { "Redo" } else { "Undo" }), rec.title), ..self.key_line("undo", Cmd::Undo) }
                .tip(tr("Put the branches back where they were before the last action; you see what will be done first")),
            (None, Some(pushed)) => line(format!("{} {pushed}", tr("Undo")), Cmd::Undo).enabled(false).tip(tr("The last action sent commits to the server; that cannot be undone from here")),
            (None, None) => line(tr("Undo"), Cmd::Undo).enabled(false).tip(tr("Nothing to undo yet: the last action that moved a branch, a tag or a stash can be undone here")),
        };
        let mut v: Vec<Node> = vec![
            undo.into(),
            Node::Separator,
            self.key_line("commit", Cmd::Commit).into(),
            self.key_line("push", Cmd::Push).into(),
            self.key_line("pull", Cmd::Pull).into(),
            line(tr("Fetch"), Cmd::Fetch).into(),
            Node::Separator,
            line(tr("New Branch…"), Cmd::NewBranch).into(),
            line(tr("New Tag…"), Cmd::NewTag).into(),
            line(tr("Reflog"), Cmd::Reflog).tip(tr("Where HEAD has been: find and bring back commits lost after a reset, a rebase or a deleted branch")).into(),
            line(tr("Checkout Tag or Revision…"), Cmd::Checkout).into(),
            line(tr("Bisect…"), Cmd::Bisect).tip(tr("Find the commit that broke something by trying commits between a good and a bad one")).into(),
            Node::Separator,
            line(tr("Stash Changes…"), Cmd::Stash).into(),
            line(tr("Unstash Changes…"), Cmd::Unstash).into(),
            Node::Separator,
            line(tr("Create Patch…"), Cmd::CreatePatch).enabled(open).tip(tr("Save the local changes to a .patch file")).into(),
            line(tr("Apply Patch…"), Cmd::ApplyPatch).enabled(open).tip(tr("Apply a .patch or .diff file (you can also drop one on the window)")).into(),
            line(tr("Clean…"), Cmd::Clean).tip(tr("Delete the files that are not in Git (git clean); the list is shown first")).into(),
            menu(tr("LFS"), open, vec![
                line(tr("Pull"), Cmd::LfsPull).tip(tr("Download the LFS files of the current commit and put them into the working folder (git lfs pull)")).into(),
                line(tr("Fetch"), Cmd::LfsFetch).tip(tr("Download the LFS files of the current commit without touching the working folder (git lfs fetch)")).into(),
                line(tr("Fetch All"), Cmd::LfsFetchAll).tip(tr("Download the LFS files of every branch and commit: may be a lot (git lfs fetch --all)")).into(),
                Node::Separator,
                line(tr("Tracked Patterns…"), Cmd::LfsPatterns).tip(tr("Which files of the repository are kept in LFS")).into(),
            ]),
        ];
        // Create Pull Request…: for the current branch.
        if let Some(site) = self.site() {
            let head = self.repo.as_ref().and_then(|r| r.state.head_branch.as_deref());
            let there = head.is_some_and(|h| self.branch_on_remote(h, RefKind::Local).is_some());
            let tip = match (there, head) {
                (true, _) => tr("Ask to merge the current branch into another one on the hosting"),
                (_, None) => tr("HEAD is detached: check out a branch first"),
                _ => tr("Push the branch first"),
            };
            v.push(line(format!("{}…", trf("Create {}", &[&tr(site.kind.request())])), Cmd::NewRequest).enabled(there).tip(tip).into());
        }
        if self.repo.as_ref().is_some_and(|r| !r.submodules.is_empty()) {
            v.push(line(tr("Update Submodules"), Cmd::Submodules).tip(tr("Check out the recorded commit in every submodule, fetching the ones that are not there yet (git submodule update --init --recursive)")).into());
        }
        v.push(Node::Separator);
        v.push(line(tr("Git Config…"), Cmd::GitConfig).enabled(open).tip(tr("Remotes, user name and email, and other git settings")).into());
        if let Some(op) = self.repo.as_ref().and_then(|r| r.state.operation) {
            v.push(Node::Separator);
            if op != git::Operation::Merge {
                v.push(line(format!("Continue {}", op.title()), Cmd::Continue(op)).into());
            }
            v.push(line(format!("Abort {}", op.title()), Cmd::Abort(op)).into());
        }
        v
    }

    fn view_menu(&self) -> Vec<Node> {
        vec![
            line(tr("Favorite Repositories"), Cmd::ShowFavorites).check(self.show_favorites).into(),
            line(tr("Commit Panel"), Cmd::ShowCommit).check(self.show_commit).into(),
            line(tr("Branches"), Cmd::ShowBranches).check(self.show_branches).into(),
            line(tr("Commit Details"), Cmd::ShowDetails).check(self.show_details).into(),
            Node::Separator,
            line(tr("Log"), Cmd::Log).into(),
            line(tr("Console"), Cmd::Console).into(),
            Node::Separator,
            self.key_line("refresh", Cmd::Refresh).into(),
        ]
    }

    fn help_menu(&self) -> Vec<Node> {
        let update = match self.update_found() {
            Some(r) => trf("Update to {}…", &[&r.version]),
            None => tr("Check for Updates…").to_string(),
        };
        let mut v: Vec<Node> = vec![
            self.key_line("palette", Cmd::Palette).into(),
            line(tr("Keyboard Shortcuts"), Cmd::Shortcuts).into(),
            line(tr("Changelog"), Cmd::Changelog).into(),
            line(update, Cmd::Update).tip(tr("Look on GitHub for a newer version of RefBraid")).into(),
            Node::Separator,
            menu(tr("Examples"), true, vec![
                line(tr("Sample Repository"), Cmd::Sample).tip(tr("A small repository with branches, tags and history, to try things out")).into(),
                line(tr("Merge Conflicts"), Cmd::ConflictExample).tip(tr("A sample repository stopped by merge conflicts of every kind, to try resolving them")).into(),
            ]),
        ];
        if !NATIVE {
            v.push(line(tr("About"), Cmd::About).into());
        }
        v
    }

    /// Do what a line of the menus stands for.
    pub fn run_menu(&mut self, ctx: &egui::Context, cmd: Cmd) {
        match cmd {
            Cmd::Open => self.choose_folder(),
            Cmd::Clone => self.open_clone(),
            Cmd::NewRepository => self.new_repository(),
            Cmd::OpenRecent(p) => self.open(&p),
            Cmd::Settings => self.show_settings = true,
            Cmd::Integrate => self.install_integration(),
            Cmd::CloseRepository => match self.repo.as_ref().map(|r| r.path.clone()) {
                Some(p) => self.close_repo_tab(&p),
                None => self.repo = None,
            },
            Cmd::Exit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Cmd::Undo => self.open_undo(),
            Cmd::Commit => self.open_commit(),
            Cmd::Push => self.open_push_dialog(),
            Cmd::Pull => self.open_pull_dialog(),
            Cmd::Fetch => self.fetch(),
            Cmd::NewBranch => self.open_new_branch("HEAD"),
            Cmd::NewTag => self.dialog = Some(Dialog::NewTag { rev: "HEAD".into(), name: String::new(), message: String::new() }),
            Cmd::Reflog => self.open_reflog(),
            Cmd::Checkout => self.dialog = Some(Dialog::Checkout { rev: String::new() }),
            Cmd::Bisect => self.open_bisect_dialog(None, None),
            Cmd::Stash => self.open_stash_dialog(),
            Cmd::Unstash => {
                self.show_commit = true;
                self.commit_tab = CommitTab::Stash;
            }
            Cmd::CreatePatch => self.open_create_patch(vec![]),
            Cmd::ApplyPatch => self.choose_patch(),
            Cmd::Clean => self.open_clean(),
            Cmd::LfsPull => self.run_lfs("LFS pull", crate::lfs::pull_args()),
            Cmd::LfsFetch => self.run_lfs("LFS fetch", crate::lfs::fetch_args(false)),
            Cmd::LfsFetchAll => self.run_lfs("LFS fetch", crate::lfs::fetch_args(true)),
            Cmd::LfsPatterns => self.open_lfs_patterns(),
            Cmd::NewRequest => {
                let head = self.repo.as_ref().and_then(|r| r.state.head_branch.clone());
                if let Some((remote, branch)) = head.and_then(|h| self.branch_on_remote(&h, RefKind::Local)) {
                    self.open_new_request(&remote, &branch);
                }
            }
            Cmd::Submodules => self.confirm_submodule_update(None),
            Cmd::GitConfig => self.open_git_config(),
            Cmd::Continue(op) => self.run_job(Job::one(&format!("Continue {}", op.title()), &[op.command(), "--continue"])),
            Cmd::Abort(op) => self.run_job(Job::one(&format!("Abort {}", op.title()), &[op.command(), "--abort"])),
            Cmd::ShowFavorites => self.toggle_favorites(),
            Cmd::ShowCommit => self.show_commit = !self.show_commit,
            Cmd::ShowBranches => self.show_branches = !self.show_branches,
            Cmd::ShowDetails => self.show_details = !self.show_details,
            Cmd::Log => self.tab = Tab::Log,
            Cmd::Console => self.tab = Tab::Console,
            Cmd::Refresh => self.refresh(),
            Cmd::Palette => self.run_action("palette"),
            Cmd::Shortcuts => self.shortcuts(),
            Cmd::Changelog => self.dialog = Some(Dialog::Changelog),
            Cmd::Update => {
                if self.update_found().is_some() {
                    self.update.open = true;
                } else {
                    self.check_for_updates(ctx);
                }
            }
            Cmd::Sample => {
                if let Some(d) = crate::demo::ensure_demo() {
                    self.open(&d);
                }
            }
            Cmd::ConflictExample => self.open_conflict_example(),
            Cmd::About => self.open_about(),
        }
    }

    /// The main menus drawn in the title bar; returns the right edge of the last one.
    pub fn menus(&mut self, ui: &mut Ui) -> f32 {
        let nodes = self.main_menus();
        let mut chosen = None;
        let right = egui::MenuBar::new().ui(ui, |ui| self.draw_nodes(ui, &nodes, &mut chosen)).inner;
        if let Some(cmd) = chosen {
            self.run_menu(&ui.ctx().clone(), cmd);
        }
        right
    }

    fn draw_nodes(&mut self, ui: &mut Ui, nodes: &[Node], chosen: &mut Option<Cmd>) -> f32 {
        let mut right = 0.0;
        for n in nodes {
            match n {
                Node::Separator => {
                    ui.separator();
                }
                Node::Menu { title, enabled, nodes } => {
                    let r = ui.add_enabled_ui(*enabled, |ui| ui.menu_button(title.as_str(), |ui| self.draw_nodes(ui, nodes, chosen)).response.rect).inner;
                    right = r.right();
                }
                Node::Recent { title, repos } => {
                    ui.menu_button(title.as_str(), |ui| match crate::chrome::recent_list(ui, repos, &self.settings.fav_repos) {
                        Some(crate::chrome::RecentPick::Open(r)) => *chosen = Some(Cmd::OpenRecent(r)),
                        Some(crate::chrome::RecentPick::Star(r)) => self.toggle_favorite_repo(&r),
                        None => {}
                    });
                }
                Node::Line(l) => {
                    let resp = match l.check {
                        Some(mut on) => ui.add_enabled(l.enabled, egui::Checkbox::new(&mut on, l.title.as_str())),
                        None => {
                            let key = crate::keymap::shown(&l.key);
                            let b = match (&l.cmd, key.is_empty()) {
                                (_, true) => egui::Button::new(l.title.as_str()),
                                (Cmd::Undo, _) => egui::Button::new(l.title.as_str()).shortcut_text(key.into_owned()),
                                // After a gap, its shortcut.
                                _ => egui::Button::new(format!("{}    {key}", l.title)),
                            };
                            ui.add_enabled(l.enabled, b)
                        }
                    };
                    let resp = if l.tip.is_empty() { resp } else { resp.on_hover_text(&l.tip).on_disabled_hover_text(&l.tip) };
                    if resp.clicked() {
                        *chosen = Some(l.cmd.clone());
                    }
                }
            }
        }
        right
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testrepo::TestRepo;

    fn lines(nodes: &[Node]) -> Vec<Line> {
        nodes.iter().flat_map(|n| match n {
            Node::Line(l) => vec![l.clone()],
            Node::Menu { nodes, .. } => lines(nodes),
            _ => vec![],
        }).collect()
    }

    #[test]
    fn menus_follow_the_state_of_the_window() {
        let t = TestRepo::new("menus");
        t.write("a.txt", "one\n");
        t.commit("first");
        let mut app = t.app();
        let ctx = egui::Context::default();
        let of = |app: &App, cmd: Cmd| lines(&app.main_menus()).into_iter().find(|l| l.cmd == cmd);
        assert_eq!(of(&app, Cmd::Commit).unwrap().key, "Ctrl+K");
        assert!(!of(&app, Cmd::Undo).unwrap().enabled);
        // Settings, Exit and About are in the program's own menu on a Mac.
        for cmd in [Cmd::Settings, Cmd::Exit, Cmd::About] {
            assert_eq!(of(&app, cmd).is_none(), NATIVE);
        }
        let shown = app.show_commit;
        assert_eq!(of(&app, Cmd::ShowCommit).unwrap().check, Some(shown));
        app.run_menu(&ctx, Cmd::ShowCommit);
        assert_eq!(of(&app, Cmd::ShowCommit).unwrap().check, Some(!shown));
        crate::keymap::set(&mut app.settings.keys, "commit", "Ctrl+J");
        assert_eq!(of(&app, Cmd::Commit).unwrap().key, "Ctrl+J");
        app.repo = None;
        assert!(matches!(&app.main_menus()[1], Node::Menu { enabled: false, .. }));
    }
}
