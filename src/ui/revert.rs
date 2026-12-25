//! Taking changes back: the buttons for it, and the strip that says how it went and
//! undoes it.

use std::{ops::Range, path::PathBuf, rc::Rc, sync::Arc};

use nsh_core::{
    EllipsizeMode,
    element::{Owner, Stored},
    prelude::*,
};

use super::{
    State, Tab,
    commit::{note, words},
    ignore, palette,
    resolve::kept_folder,
    tools,
};
use crate::svn::{
    Change, ChangeKind, RevertError, RevertProblem, Reverted, Rule, RuleChange, Seen, SvnError,
    Swap, covered, find,
};

/// What undoing needs.
#[derive(Clone)]
enum Before {
    Reverted(Arc<Reverted>),
    Rule(Arc<RuleChange>),
}

/// One change that can be undone.
struct Entry {
    /// What was done, such as `Reverted 2 lines in src/moon.rs`.
    title: String,
    /// What to say when it is undone.
    undone: String,
    path: String,
    before: Before,
    /// The paths that were ticked, and are no longer.
    ticked: Vec<String>,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Entry) -> bool {
        std::ptr::eq(self, other)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Job {
    Revert,
    Undo,
    Rule,
}

/// Tries what failed again.
type Again = tools::Once<dyn Fn()>;

/// What the strip says.
#[derive(Clone, PartialEq)]
enum Strip {
    Hidden,
    Reverted(Rc<Entry>),
    Undone(String),
    Failed {
        path: String,
        error: RevertError,
        /// It can be tried again.
        again: bool,
        /// Tries it again after a cleanup.
        then: Option<Again>,
    },
}

/// What was reverted since the folder was opened. Every part is a handle, as in [`State`].
#[derive(Clone, Copy)]
pub struct Reverts {
    running: Signal<Option<Job>>,
    strip: Signal<Strip>,
    /// The newest one is last.
    done: Signal<Vec<Rc<Entry>>>,
    /// The user asked to close the window meanwhile.
    closing: Signal<bool>,
    /// The app's owner: a revert must outlive the panel that started it.
    owner: Stored<Owner>,
}

impl Reverts {
    pub fn new() -> Reverts {
        Reverts {
            running: signal(None),
            strip: signal(Strip::Hidden),
            done: signal(Vec::new()),
            closing: signal(false),
            owner: stored(Owner::current()),
        }
    }

    pub fn running(self) -> bool {
        self.running.with(Option::is_some)
    }

    pub fn folder_changed(self) {
        self.strip.set(Strip::Hidden);
        self.done.set(Vec::new());
    }

    /// The user asked to close the window. It waits for what runs.
    pub fn close_pressed(self) {
        if untracked(|| self.running()) {
            self.closing.set(true);
        }
    }

    fn is(self, job: Job) -> bool {
        self.running.get() == Some(job)
    }
}

/// What to take back.
#[derive(Clone)]
pub enum What {
    /// The change with all that goes along, unless it changed since it was seen.
    All(Seen),
    /// Lines of the text that shows: the old and the new one.
    Lines(SharedString, SharedString, Vec<Swap>),
}

/// How many lines of the diff `swaps` take back.
fn count(swaps: &[Swap]) -> usize {
    swaps
        .iter()
        .map(|swap| swap.old.len().max(swap.new.len()))
        .sum()
}

fn lines(count: usize) -> String {
    match count {
        1 => "1 line".to_owned(),
        n => format!("{n} lines"),
    }
}

impl State {
    pub fn start_revert(self, change: Change, what: What) {
        let reverts = self.reverts;
        if untracked(|| self.busy()) {
            return;
        }
        let (Some(client), Some(root), Some(snapshot)) =
            untracked(|| (self.client.get(), self.folder.get(), self.snapshot.get()))
        else {
            return;
        };
        let changes = snapshot.changes;
        let path = change.path.clone();
        let Some(kept) = kept_folder() else {
            let error =
                RevertError::new(RevertProblem::NotKept, "There is no folder for settings.");
            self.revert_failed(path, error, false, None);
            return;
        };
        let then: Again = {
            let (change, what) = (change.clone(), what.clone());
            tools::Once(Rc::new(move || {
                self.start_revert(change.clone(), what.clone());
            }))
        };

        // Where to go on afterwards. After some lines, the rest of the file.
        let mut next = Some(path.clone());
        let mut ticked = Vec::new();
        let (words, job): (String, Box<dyn FnOnce() -> _ + Send>) = match what {
            What::Lines(old, new, swaps) => (
                format!("{} in {path}", lines(count(&swaps))),
                Box::new(move || client.revert_lines(&root, &change, (&old, &new), &swaps, &kept)),
            ),
            What::All(seen) => {
                let found = covered(&changes, &path);
                let after = found.last().map_or(0, |last| last + 1);
                next = (after..changes.len())
                    .chain((0..after).rev())
                    .find(|at| found.binary_search(at).is_err())
                    .map(|at| changes[at].path.clone());
                let items: Vec<Change> = found.iter().map(|at| changes[*at].clone()).collect();
                let is_ticked = |c: &&Change| untracked(|| self.commit.is_ticked(c));
                ticked = items
                    .iter()
                    .filter(is_ticked)
                    .map(|c| c.path.clone())
                    .collect();
                let words = match items.len() {
                    0 | 1 => path.clone(),
                    n => format!("{path} and {} more", n - 1),
                };
                let at = path.clone();
                let job = move || client.revert(&root, &at, &items, &seen, &kept);
                (words, Box::new(job))
            }
        };

        self.run(Job::Revert, job, move |result| match result {
            Ok(reverted) => {
                let gone: Vec<&Change> = changes
                    .iter()
                    .filter(|c| ticked.contains(&c.path))
                    .collect();
                // An added file is unversioned now, and would be added again.
                self.commit.tick(&gone, false);
                let entry = Rc::new(Entry {
                    title: format!("Reverted {words}"),
                    undone: format!("Brought back {words}"),
                    path,
                    before: Before::Reverted(Arc::new(reverted)),
                    ticked,
                });
                reverts.done.update(|done| done.push(entry.clone()));
                reverts.strip.set(Strip::Reverted(entry));
                self.picked.set(next);
            }
            Err(error) => {
                self.picked.set(Some(path.clone()));
                self.revert_failed(path, error, false, Some(then));
            }
        });
    }

    /// Adds an ignore rule, or removes it. It can be undone like a revert.
    pub fn change_rule(self, rule: Rule, add: bool) {
        let reverts = self.reverts;
        if untracked(|| self.busy()) {
            return;
        }
        let found = untracked(|| (self.client.get(), self.folder.get()));
        let (Some(client), Some(root)) = found else {
            return;
        };
        let then: Again = {
            let rule = rule.clone();
            tools::Once(Rc::new(move || self.change_rule(rule.clone(), add)))
        };
        let words = ignore::title(&rule);
        let path = rule.folder.clone();
        let job = move || client.change_rule(&root, &rule, add);
        self.run(Job::Rule, Box::new(job), move |result| match result {
            Ok(None) => reverts.strip.set(Strip::Undone(match add {
                true => format!("{words} was ignored already"),
                false => format!("{words} was not ignored any more"),
            })),
            Ok(Some(change)) => {
                let ignores = format!("Ignoring {words}");
                let shows = format!("No longer ignoring {words}");
                let (title, undone) = if add {
                    (ignores, shows)
                } else {
                    (shows, ignores)
                };
                let entry = Rc::new(Entry {
                    title,
                    undone,
                    path: path.clone(),
                    before: Before::Rule(Arc::new(change)),
                    ticked: Vec::new(),
                });
                reverts.done.update(|done| done.push(entry.clone()));
                reverts.strip.set(Strip::Reverted(entry));
                self.tab.set(Tab::Changes);
                self.picked.set(Some(path));
            }
            Err(error) => {
                self.tab.set(Tab::Changes);
                self.revert_failed(path, error, false, Some(then));
            }
        });
    }

    /// Undoes the newest one.
    pub fn start_undo(self) {
        let reverts = self.reverts;
        let newest = move || reverts.done.with(|done| done.last().cloned());
        let (Some(entry), Some(client), Some(root)) =
            untracked(|| (newest(), self.client.get(), self.folder.get()))
        else {
            return;
        };
        if untracked(|| self.busy()) {
            return;
        }
        let before = entry.before.clone();
        let job = move || match before {
            Before::Reverted(reverted) => client.undo(&root, &reverted),
            Before::Rule(change) => client.undo_rule(&root, &change),
        };
        self.run(Job::Undo, Box::new(job), move |result| {
            // One that can't be undone any more must not hide the ones before it.
            let again = matches!(&result, Err(e) if !matches!(
                e.problem,
                RevertProblem::ChangedAfter | RevertProblem::RuleChangedAfter
            ));
            if !again {
                reverts.done.update(|done| {
                    done.pop();
                });
            }
            self.picked.set(Some(entry.path.clone()));
            match result {
                Ok(()) => {
                    self.commit.tick_again(&entry.ticked);
                    reverts.strip.set(Strip::Undone(entry.undone.clone()));
                }
                Err(error) => {
                    let then: Again = tools::Once(Rc::new(move || self.start_undo()));
                    self.revert_failed(entry.path.clone(), error, again, Some(then));
                }
            }
        });
    }

    fn revert_failed(self, path: String, error: RevertError, again: bool, then: Option<Again>) {
        let strip = Strip::Failed {
            path,
            error,
            again,
            then,
        };
        self.reverts.strip.set(strip);
    }

    /// Runs `work` to its end, whatever happens to the panel, and reads everything again.
    fn run<T: Send + 'static>(
        self,
        job: Job,
        work: Box<dyn FnOnce() -> Result<T, RevertError> + Send>,
        finish: impl FnOnce(Result<T, RevertError>) + 'static,
    ) {
        let reverts = self.reverts;
        reverts.running.set(Some(job));
        let owner = reverts.owner.with(|owner| *owner);
        owner.run(|| {
            spawn(async move {
                // Not `in_background`: that ends `svn` when its future is dropped.
                let result = blocking(work)
                    .await
                    .unwrap_or_else(|e| Err(RevertError::from(SvnError::Io(e.to_string()))));
                let done = result.is_ok();
                let closing = reverts.closing.get_untracked();
                batch(|| {
                    reverts.closing.set(false);
                    reverts.running.set(None);
                    self.resolve.hide_outcome();
                    finish(result);
                    self.snapshot.refetch();
                    self.ask_again();
                });
                if closing && done && untracked(|| self.resolve.unfinished()) == 0 {
                    self.window.with(|window| window.close());
                }
            });
        });
    }
}

/// Whether single lines of `change` can go back.
pub fn has_lines(change: &Change) -> bool {
    match change.kind {
        ChangeKind::Modified => true,
        ChangeKind::Added => change.copied,
        _ => false,
    }
}

/// What the button that takes all of `change` back says.
fn label(changes: &[Change], change: &Change) -> String {
    let found = covered(changes, &change.path);
    let halves = |at: usize| {
        let other = &changes[at];
        other.path == change.path
            || other.moved_from.as_deref() == Some(&change.path)
            || other.moved_to.as_deref() == Some(&change.path)
    };
    match found.len() {
        0 | 1 => match change.kind {
            ChangeKind::Modified => "Revert file".to_owned(),
            ChangeKind::Properties => "Revert properties".to_owned(),
            _ => "Revert".to_owned(),
        },
        2 if found.iter().all(|at| halves(*at)) => "Revert move".to_owned(),
        n => format!("Revert {n} changes"),
    }
}

/// Takes all of `change` back. `seen` is from before its diff was read.
pub fn whole(state: State, change: Change, seen: Seen) -> impl IntoElement {
    let words = untracked(|| {
        let changes = state.snapshot.get().map(|s| s.changes).unwrap_or_default();
        // It may be gone while the list is read again.
        match find(&changes, &change.path) {
            Some(_) => label(&changes, &change),
            None => "Revert".to_owned(),
        }
    });
    let shown = move || match state.reverts.is(Job::Revert) {
        true => "Reverting…".to_owned(),
        false => words.clone(),
    };
    compact(shown, move || {
        state.start_revert(change.clone(), What::All(seen.clone()));
    })
    .disabled(move || state.busy())
    .test_id("revert")
}

/// A button as small as those in the title bar.
pub fn compact(
    label: impl IntoReactive<SharedString>,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    nsh_base::button()
        .on_press(on_press)
        .disabled_style(|s| s.opacity(0.45))
        .px_3()
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(palette::border())
        .hover(|s| s.bg(palette::hover()))
        .active(|s| s.bg(palette::selected()))
        .child(text(label).text_xs().font_weight(FontWeight::MEDIUM))
}

/// The button of a block, or of the lines that are picked.
pub fn in_text(
    state: State,
    change: &Change,
    (old, new): (SharedString, SharedString),
    swaps: Vec<Swap>,
    is_block: bool,
) -> impl IntoElement {
    let words = match is_block {
        true => "Revert".to_owned(),
        false => format!("Revert {}", lines(count(&swaps))),
    };
    let spoken = match (is_block, swaps.first()) {
        (true, Some(swap)) => format!("Revert the block at line {}", place(swap).start + 1),
        _ => words.clone(),
    };
    let change = change.clone();
    nsh_base::button()
        .on_press(move || {
            let what = What::Lines(old.clone(), new.clone(), swaps.clone());
            state.start_revert(change.clone(), what);
        })
        .disabled(move || state.busy())
        .disabled_style(|s| s.opacity(0.45))
        .accessibility_label(spoken)
        .test_id(if is_block {
            "revert-block"
        } else {
            "revert-lines"
        })
        .h(px(18.0))
        .mt(px(1.0))
        .px_2()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .border_1()
        .border_color(if is_block {
            palette::border()
        } else {
            palette::accent()
        })
        .bg(palette::panel())
        .hover(|s| s.bg(palette::selected()))
        .child(
            text(words)
                // The diff's own font is for code.
                .font_family("Segoe UI, sans-serif")
                .text_size(px(11.0))
                .line_height(px(14.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::foreground()),
        )
}

/// Where a block is in the new text, or in the old one if it is only there.
fn place(swap: &Swap) -> &Range<usize> {
    if swap.new.is_empty() {
        &swap.old
    } else {
        &swap.new
    }
}

/// Says how the last revert went, and undoes it. Ctrl+Z does too.
pub fn outcome(state: State) -> impl IntoElement {
    let reverts = state.reverts;
    // A text box that is typed in keeps its own.
    on_key_with("mod+z", KeyOptions::default(), move |_| {
        if state.tab.get_untracked() == Tab::Changes {
            state.start_undo();
        }
    });
    dynamic(move || {
        if state.tab.get() != Tab::Changes {
            return view().into_element();
        }
        match reverts.strip.get() {
            Strip::Hidden => view().into_element(),
            Strip::Reverted(entry) => strip(
                state,
                entry.title.clone(),
                palette::added(),
                match &entry.before {
                    Before::Reverted(_) => "The version from before is kept for 30 days.",
                    Before::Rule(_) => {
                        "This is a local change of the folder's properties. Commit it to share it."
                    }
                },
                String::new(),
                match &entry.before {
                    Before::Reverted(reverted) => Some(reverted.kept.clone()),
                    Before::Rule(_) => None,
                },
                (None, Some("Undo")),
            ),
            Strip::Undone(what) => {
                let next = reverts.done.with_untracked(|done| done.last().cloned());
                strip(
                    state,
                    what,
                    palette::added(),
                    match &next {
                        Some(_) => "Undo once more takes back what was done before that.",
                        None => "It is as it was before.",
                    },
                    String::new(),
                    None,
                    (None, next.map(|_| "Undo")),
                )
            }
            Strip::Failed {
                path,
                error,
                again,
                then,
            } => {
                let locked = error.problem == RevertProblem::WorkingCopyLocked;
                let (title, advice) = error.problem.explanation(&path);
                // The title names the item already, and for a locked copy Subversion only
                // asks for the cleanup that the button does.
                let detail = if locked || error.detail == path {
                    String::new()
                } else {
                    error.detail
                };
                strip(
                    state,
                    title,
                    palette::deleted(),
                    advice,
                    detail,
                    error.kept,
                    (
                        then.filter(|_| locked),
                        (again && !locked).then_some("Try again"),
                    ),
                )
            }
        }
    })
}

fn strip(
    state: State,
    title: String,
    color: AdaptiveColor,
    advice: &'static str,
    detail: String,
    kept: Option<PathBuf>,
    // Cleans up and tries again, and undoes.
    (clean_up, undo): (Option<Again>, Option<&'static str>),
) -> AnyElement {
    let reverts = state.reverts;
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .px_4()
        .py_2()
        .border_b_1()
        .border_color(palette::border())
        .bg(palette::panel())
        .child(
            view()
                .flex_1()
                .child(
                    text(title)
                        .test_id("reverted")
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color)
                        .number_of_lines(2)
                        .text_overflow(EllipsizeMode::Middle),
                )
                .children(
                    (!advice.is_empty()).then(|| note(|| advice.to_owned(), palette::muted())),
                )
                .children((!detail.is_empty()).then(|| words(detail))),
        )
        .children(kept.map(|kept| compact("Show it", move || show(kept.clone()))))
        .children(clean_up.map(|tools::Once(then)| {
            let then: tools::Then = Rc::new(move || then());
            compact("Clean up and try again", move || {
                state.clean_up(Some(then.clone()));
            })
            .disabled(move || state.busy())
            .test_id("clean-up-and-go-on")
        }))
        .children(undo.map(|label| {
            let words = move || match reverts.is(Job::Undo) {
                true => "Undoing…",
                false => label,
            };
            compact(words, move || state.start_undo())
                .disabled(move || state.busy())
                .accessibility_hint("Ctrl+Z")
                .test_id("undo")
        }))
        .child(
            nsh_base::button()
                .on_press(move || reverts.strip.set(Strip::Hidden))
                .accessibility_label("Hide")
                .test_id("hide-reverted")
                .size(px(28.0))
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .hover(|s| s.bg(palette::hover()))
                .child(text("✕").text_xs().text_color(palette::muted())),
        )
        .into_element()
}

/// Opens the folder with the versions from before.
pub fn show(kept: PathBuf) {
    let shown = open_path(kept);
    spawn(async move {
        if let Err(error) = shown.await {
            log::warn!("could not show the kept versions: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_says_what_goes_along() {
        let change = |path: &str, kind| Change {
            path: path.into(),
            kind,
            ..Change::default()
        };
        let moved = Change {
            moved_from: Some("old".into()),
            copied: true,
            ..change("new", ChangeKind::Added)
        };
        let gone = Change {
            moved_to: Some("new".into()),
            ..change("old", ChangeKind::Deleted)
        };
        let changes = [
            change("a", ChangeKind::Modified),
            change("d", ChangeKind::Added),
            change("d/1", ChangeKind::Added),
            change("d/2", ChangeKind::Added),
            moved,
            gone,
            change("p", ChangeKind::Properties),
        ];
        let labels = changes.iter().map(|c| label(&changes, c));
        assert_eq!(
            labels.collect::<Vec<_>>(),
            [
                "Revert file",
                "Revert 3 changes",
                "Revert",
                "Revert",
                "Revert move",
                "Revert move",
                "Revert properties"
            ]
        );
    }

    #[test]
    fn a_changed_line_counts_once() {
        let swaps = [
            Swap {
                old: 1..2,
                new: 1..2,
            },
            Swap {
                old: 5..5,
                new: 5..7,
            },
        ];
        assert_eq!(lines(count(&swaps)), "3 lines");
        assert_eq!(lines(count(&swaps[..1])), "1 line");
    }
}
