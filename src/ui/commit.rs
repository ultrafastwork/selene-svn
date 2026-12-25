//! Ticking changes and committing them: the message box under the list.

use std::{
    collections::HashSet,
    rc::Rc,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use nsh_base::{button, checkbox, input};
use nsh_core::{
    element::{Owner, Stored, color},
    keymap::{OverFocused, When},
    prelude::*,
};

use super::{Snapshot, State, palette, prompts, tools};
use crate::svn::{Change, CommitError, CommitProblem, CommitProgress, Committed, Plan, SvnError};

/// How often the progress on screen follows the commit.
const TICK: Duration = Duration::from_millis(100);

/// How many required paths are named before the rest is counted.
const NAMED: usize = 3;

#[derive(Clone, PartialEq)]
enum Stage {
    Idle,
    Running(CommitProgress),
    Done(Committed),
    Failed(CommitError),
}

/// What the ticked changes amount to.
#[derive(Clone, Default, PartialEq)]
struct Summary {
    ticked: usize,
    add: usize,
    delete: usize,
    /// Ticked files that this working copy has locked.
    locked: usize,
    /// Paths that go along because Subversion requires it.
    required: Rc<[String]>,
}

/// The commit being written. Every part is a handle, as in [`State`].
#[derive(Clone, Copy)]
pub struct Commit {
    /// The ticked paths. One that is no longer a change does not count.
    ticked: Signal<HashSet<String>>,
    message: Signal<String>,
    /// The locks on what is committed stay.
    keep_locks: Signal<bool>,
    stage: Signal<Stage>,
    /// The user asked to close the window during a commit.
    closing: Signal<bool>,
    /// The app's owner: a commit must outlive the panel that started it.
    owner: Stored<Owner>,
}

impl Commit {
    pub fn new() -> Commit {
        Commit {
            ticked: signal(HashSet::new()),
            message: signal(String::new()),
            keep_locks: signal(false),
            stage: signal(Stage::Idle),
            closing: signal(false),
            owner: stored(Owner::current()),
        }
    }

    pub fn running(self) -> bool {
        self.stage.with(|s| matches!(s, Stage::Running(_)))
    }

    pub fn is_ticked(self, change: &Change) -> bool {
        change.kind.can_commit() && self.ticked.with(|t| t.contains(&change.path))
    }

    pub fn tick(self, changes: &[&Change], on: bool) {
        self.ticked.update(|ticked| {
            for change in changes {
                if !on {
                    ticked.remove(&change.path);
                } else if change.kind.can_commit() {
                    ticked.insert(change.path.clone());
                }
            }
        });
    }

    /// Ticks `paths` that were ticked before.
    pub fn tick_again(self, paths: &[String]) {
        self.ticked
            .update(|ticked| ticked.extend(paths.iter().cloned()));
    }

    /// Forgets the ticks of paths that are not in `changes`, so one that comes
    /// back much later is not ticked by surprise.
    pub fn keep_only(self, changes: &[Change]) {
        let known: HashSet<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        self.ticked
            .update(|ticked| ticked.retain(|path| known.contains(path.as_str())));
    }

    /// Another folder was opened. The message stays: it may have taken a while
    /// to write, and nothing is ticked to go with it.
    pub fn folder_changed(self) {
        self.ticked.set(HashSet::new());
        self.keep_locks.set(false);
        self.stage.set(Stage::Idle);
    }

    /// The user asked to close the window. It waits for a running commit.
    pub fn close_pressed(self) {
        if self
            .stage
            .with_untracked(|s| matches!(s, Stage::Running(_)))
        {
            self.closing.set(true);
        }
    }
}

impl State {
    fn can_commit(self, summary: &Summary) -> bool {
        summary.ticked > 0
            && !self.busy()
            && self.commit.message.with(|m| !m.trim().is_empty())
            && self
                .snapshot
                .with(|s| s.is_some_and(|s| self.is_current(s)))
    }

    fn start_commit(self) {
        let commit = self.commit;
        let (Some(client), Some(snapshot)) = (self.client.get(), self.snapshot.get()) else {
            return;
        };
        let ticked: Vec<Change> = snapshot
            .changes
            .iter()
            .filter(|c| commit.is_ticked(c))
            .cloned()
            .collect();
        let message = commit.message.get();
        let keep_locks = commit.keep_locks.get();
        let root = snapshot.working_copy.path.clone();
        commit.stage.set(Stage::Running(CommitProgress::Preparing));

        let latest = Arc::new(Mutex::new(CommitProgress::Preparing));
        let shown = latest.clone();
        let owner = commit.owner.with(|owner| *owner);
        let window = self.window;
        owner.run(|| {
            let ticker = set_interval(TICK, move || {
                let progress = *shown.lock().unwrap_or_else(PoisonError::into_inner);
                if commit.running() {
                    commit.stage.set(Stage::Running(progress));
                }
            });
            spawn(async move {
                // Not `in_background`: that ends `svn` when its future is dropped.
                let result = blocking(move || {
                    client.commit(&root, &ticked, &message, keep_locks, &|progress| {
                        *latest.lock().unwrap_or_else(PoisonError::into_inner) = progress;
                    })
                })
                .await
                .unwrap_or_else(|e| Err(CommitError::from(SvnError::Io(e.to_string()))));
                ticker.cancel();
                let done = result.is_ok();
                let closing = commit.closing.get_untracked();
                batch(|| {
                    commit.closing.set(false);
                    self.finish_commit(result);
                });
                if closing && done && untracked(|| self.resolve.unfinished()) == 0 {
                    window.with(|window| window.close());
                }
            });
        });
    }

    fn finish_commit(self, result: Result<Committed, CommitError>) {
        let commit = self.commit;
        let mut asks = true;
        match result {
            Ok(done) => {
                commit.message.set(String::new());
                commit.ticked.set(HashSet::new());
                commit.stage.set(Stage::Done(done));
            }
            Err(mut error) => {
                // A new folder is one line before it is added, and a line for each
                // thing in it after.
                let added = std::mem::take(&mut error.added);
                commit.ticked.update(|t| t.extend(added));
                // The user just said no, and is not asked again right away.
                asks = !matches!(
                    error.problem,
                    CommitProblem::Authentication | CommitProblem::Certificate
                );
                commit.stage.set(Stage::Failed(error));
            }
        }
        self.snapshot.refetch();
        if asks {
            self.ask_again();
        }
    }
}

/// The box around a tick, for a checkbox that is `on` or `partly` so.
pub fn tick_box(
    on: impl Fn() -> bool + Copy + 'static,
    partly: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let filled = move || on() || partly();
    view()
        .size(px(16.0))
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(move || {
            if filled() {
                palette::accent()
            } else {
                palette::control()
            }
        })
        .bg(move || {
            if filled() {
                palette::accent()
            } else {
                palette::background()
            }
        })
        .child(
            text(move || match (partly(), on()) {
                (true, _) => "–",
                (_, true) => "✓",
                _ => "",
            })
            .text_size(px(11.0))
            .line_height(px(14.0))
            .font_weight(FontWeight::BOLD)
            .text_color(palette::on_accent()),
        )
}

pub fn panel(state: State, hidden: impl Fn() -> usize + Copy + 'static) -> impl IntoElement {
    let commit = state.commit;
    let summary = computed(move || {
        let Some(Snapshot { changes, held, .. }) = state.snapshot.get() else {
            return Summary::default();
        };
        let plan = Plan::new(&changes, |c| commit.is_ticked(c));
        Summary {
            ticked: changes.iter().filter(|c| commit.is_ticked(c)).count(),
            add: plan.add.len(),
            delete: plan.delete.len(),
            locked: match held.is_empty() {
                true => 0,
                false => {
                    let ticked = changes.iter().filter(|c| commit.is_ticked(c));
                    ticked.filter(|c| held.contains_key(&c.path)).count()
                }
            },
            required: plan
                .required
                .iter()
                .map(|at| changes[*at].path.clone())
                .collect(),
        }
    });
    let ready = computed(move || summary.with(|s| state.can_commit(s)));
    let start = move || {
        if ready.get_untracked() {
            state.start_commit();
        }
    };
    let options = KeyOptions {
        // A text box takes Enter for itself, whatever is held with it.
        when: When::Always,
        over_focused: OverFocused::Always,
        ..KeyOptions::default()
    };
    on_key_with("mod+enter", options, move |_| start());

    // No gap: the parts between the message and the button are often empty.
    view()
        .p_3()
        .border_t_1()
        .border_color(palette::border())
        .child(
            input()
                .value(commit.message)
                .on_change(move |text: &str| commit.message.set(text.to_owned()))
                .multiline(true)
                .readonly(move || commit.running())
                .placeholder("Commit message")
                // Windows would change names from the code while they are typed.
                .auto_correct(false)
                .label("Commit message")
                .test_id("message")
                .text_sm()
                .text_color(palette::foreground())
                .placeholder_color(move || color(palette::muted()))
                .px_3()
                .py_2()
                .min_h(px(72.0))
                .max_h(px(160.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border())
                .bg(palette::background()),
        )
        .child(notes(summary, hidden))
        .child(when(
            move || summary.with(|s| s.locked > 0),
            move || keep_box(commit, summary),
        ))
        .child(dynamic(move || match commit.stage.get() {
            Stage::Idle => view().into_element(),
            Stage::Running(_) => view()
                .mt_2()
                .gap_1()
                .child(note(
                    move || {
                        commit.stage.with(|s| match s {
                            Stage::Running(progress) => describe(*progress),
                            _ => String::new(),
                        })
                    },
                    palette::accent(),
                ))
                .child(when(
                    move || commit.closing.get(),
                    || {
                        note(
                            || "Ultra SVN closes when the commit is done.".to_owned(),
                            palette::muted(),
                        )
                    },
                ))
                .into_element(),
            Stage::Done(done) => outcome(done).into_element(),
            Stage::Failed(error) => failure(state, error, start).into_element(),
        }))
        .child(
            button()
                .on_press(start)
                .disabled(move || !ready.get())
                .busy(move || commit.running())
                .test_id("commit")
                .accessibility_hint("Ctrl+Enter")
                .mt_2()
                .flex_row()
                .items_center()
                .justify_center()
                .px_4()
                .py_2()
                .rounded(px(8.0))
                .bg(palette::accent())
                .hover(|s| s.opacity(0.9))
                .active(|s| s.opacity(0.75))
                .disabled_style(|s| s.opacity(0.45))
                .child(
                    text(move || match summary.with(|s| s.ticked) {
                        _ if commit.running() => "Committing…".to_owned(),
                        0 => "Commit".to_owned(),
                        1 => "Commit 1 change".to_owned(),
                        count => format!("Commit {count} changes"),
                    })
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::on_accent()),
                ),
        )
}

/// Whether the locks on what is committed stay.
fn keep_box(commit: Commit, summary: Memo<Summary>) -> impl IntoElement {
    let label = move || match summary.with(|s| s.locked) {
        0 | 1 => "Keep my lock on 1 file".to_owned(),
        n => format!("Keep my locks on {n} files"),
    };
    checkbox()
        .checked(commit.keep_locks)
        .disabled(move || commit.running())
        .on_change(move |on: &bool| commit.keep_locks.set(*on))
        .accessibility_label(move || Some(SharedString::from(label())))
        .test_id("keep-locks")
        .mt_2()
        .rounded(px(4.0))
        .border_1()
        .border_color(palette::panel())
        .focus_visible(|s| s.border_color(palette::accent()))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(tick_box(move || commit.keep_locks.get(), || false))
                .child(text(label).text_xs()),
        )
}

/// What will happen besides committing the ticked files.
fn notes(summary: Memo<Summary>, hidden: impl Fn() -> usize + Copy + 'static) -> impl IntoElement {
    let add = move || summary.with(|s| s.add);
    let delete = move || summary.with(|s| s.delete);
    let required = move || summary.with(|s| s.required.len());
    let line = |shown: Rc<dyn Fn() -> bool>, content: Rc<dyn Fn() -> String>, color| {
        when(
            move || shown(),
            move || {
                let content = content.clone();
                note(move || content(), color).mt_2()
            },
        )
    };
    view()
        .child(line(
            Rc::new(move || add() > 0),
            Rc::new(move || match add() {
                1 => "Adds 1 unversioned item. A folder is added with everything in it.".to_owned(),
                n => {
                    format!("Adds {n} unversioned items. A folder is added with everything in it.")
                }
            }),
            palette::added(),
        ))
        .child(line(
            Rc::new(move || delete() > 0),
            Rc::new(move || match delete() {
                1 => "Deletes 1 missing item from the repository.".to_owned(),
                n => format!("Deletes {n} missing items from the repository."),
            }),
            palette::deleted(),
        ))
        .child(line(
            Rc::new(move || required() > 0),
            Rc::new(move || summary.with(|s| also(&s.required))),
            palette::muted(),
        ))
        .child(line(
            Rc::new(move || hidden() > 0),
            Rc::new(move || match hidden() {
                1 => "1 ticked change is hidden by the filter.".to_owned(),
                n => format!("{n} ticked changes are hidden by the filter."),
            }),
            palette::muted(),
        ))
}

fn also(required: &[String]) -> String {
    let named = required
        .iter()
        .take(NAMED)
        .map(|path| if path == "." { "this folder" } else { path })
        .collect::<Vec<_>>()
        .join(", ");
    match required.len().saturating_sub(NAMED) {
        0 => format!("Also commits {named}, which the ticked changes need."),
        more => format!("Also commits {named} and {more} more, which the ticked changes need."),
    }
}

fn describe(progress: CommitProgress) -> String {
    match progress {
        CommitProgress::Preparing => "Preparing…".to_owned(),
        CommitProgress::Items { done, total } => format!("Checking {done} of {total}…"),
        CommitProgress::Files(count) => format!("Sending file {count}…"),
        CommitProgress::Finishing => "Waiting for the server to finish…".to_owned(),
    }
}

fn outcome(done: Committed) -> impl IntoElement {
    let title = match done.revision {
        Some(revision) => format!("Committed revision {revision}"),
        None => "There was nothing left to commit".to_owned(),
    };
    let warning = done.warning;
    view()
        .mt_2()
        .gap_1()
        .child(
            text(title)
                .test_id("committed")
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::added()),
        )
        .children(warning.map(|warning| words(format!("The commit worked, but: {warning}"))))
}

fn failure(
    state: State,
    error: CommitError,
    again: impl Fn() + Clone + 'static,
) -> impl IntoElement {
    let CommitError {
        problem, detail, ..
    } = error;
    // Subversion's own words only ask for the cleanup that the button does.
    let locked = problem == CommitProblem::WorkingCopyLocked;
    let detail = (!locked && !detail.is_empty()).then(|| words(detail));
    view()
        .mt_2()
        .gap_1()
        .child(
            text(problem.explanation())
                .test_id("commit-error")
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::deleted()),
        )
        .children(detail)
        .children(
            locked.then(|| tools::clean_up_button(state, "Clean up and commit", again.clone())),
        )
        .children(
            matches!(
                problem,
                CommitProblem::LockTaken | CommitProblem::FileLocked
            )
            .then(|| tools::locks_button(state)),
        )
        .children(
            (problem == CommitProblem::Forbidden).then(|| prompts::sign_in_button(state, again)),
        )
}

/// Subversion's own words, which can be long.
pub fn words(content: String) -> impl IntoElement {
    scroll().max_h(px(96.0)).child(
        text(content)
            .selectable(true)
            .text_xs()
            .text_color(palette::muted()),
    )
}

pub fn note(content: impl Fn() -> String + 'static, color: AdaptiveColor) -> Text {
    text(content).text_xs().text_color(color)
}
