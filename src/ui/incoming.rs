//! What the server has that the working copy doesn't, and updating to it.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use nsh_base::{SelectItem, SelectValue, button, select};
use nsh_core::{
    EllipsizeMode,
    element::{Owner, Stored},
    prelude::*,
};

use super::{
    Client, Mark, State, Tab, action, caption,
    commit::{note, words},
    in_background, locks, palette, prompts, tools,
};
use crate::svn::{
    Cancel, ChangeKind, Incoming, IncomingItem, Meets, SvnError, UpdateError, UpdateProblem,
    UpdateProgress, Updated, is_in,
};

const ROW: f32 = 44.0;
/// How often the progress on screen follows the update.
const TICK: Duration = Duration::from_millis(100);
/// More folders than this get a search field.
const MANY_FOLDERS: usize = 12;

/// What the server answered for a folder that was open.
#[derive(Clone)]
struct Answer {
    root: PathBuf,
    incoming: Arc<Incoming>,
}

/// Whether the items edited on both sides merge, by path, for one answer.
#[derive(Clone)]
struct Merges {
    of: Arc<Incoming>,
    clean: Rc<HashMap<String, bool>>,
}

#[derive(Clone, PartialEq)]
enum Stage {
    Idle,
    Running {
        progress: UpdateProgress,
        total: usize,
    },
    Stopping,
    Done {
        updated: Updated,
        revision: u64,
    },
    Failed(UpdateError),
}

/// The update being looked at. Every part is a handle, as in [`State`].
#[derive(Clone, Copy)]
pub struct Update {
    /// The user wanted to see it for this folder. The server is never asked before.
    asked: Signal<bool>,
    /// The folder to update; `.` is everything.
    scope: Signal<String>,
    picked: Signal<Option<String>>,
    stage: Signal<Stage>,
    cancel: Stored<Option<Cancel>>,
    /// The user asked to close the window during an update.
    closing: Signal<bool>,
    /// The app's owner: an update must outlive the panel that started it.
    owner: Stored<Owner>,
}

/// What was loaded for [`Update`].
#[derive(Clone, Copy)]
pub struct Loaded {
    answer: Resource<Answer, UpdateError>,
    merges: Resource<Merges, SvnError>,
}

impl Loaded {
    pub fn is_loading(self) -> bool {
        self.answer.loading()
    }

    /// Why the server gave no answer.
    pub fn problem(self) -> Option<UpdateError> {
        self.answer.error()
    }

    /// The server's answer, if it is for the folder that is open.
    pub fn answer_for(self, folder: Signal<Option<PathBuf>>) -> Option<Arc<Incoming>> {
        let answer = self.answer.get()?;
        let same = folder.with(|f| f.as_ref() == Some(&answer.root));
        (same && self.answer.with_error(|e| e.is_none())).then_some(answer.incoming)
    }
}

impl Update {
    pub fn new() -> Update {
        Update {
            asked: signal(false),
            scope: signal(".".to_owned()),
            picked: signal(None),
            stage: signal(Stage::Idle),
            cancel: stored(None),
            closing: signal(false),
            owner: stored(Owner::current()),
        }
    }

    pub fn load(
        self,
        client: Resource<Client, SvnError>,
        folder: Signal<Option<PathBuf>>,
    ) -> Loaded {
        let answer = resource(
            move || {
                self.asked
                    .get()
                    .then(|| Some((client.get()?, folder.get()?)))?
            },
            |(client, root): (Client, PathBuf), _| async move {
                in_background(move |cancel| {
                    let incoming = Arc::new(client.incoming(&root, cancel)?);
                    Ok::<_, UpdateError>(Answer { root, incoming })
                })
                .await
            },
        );
        let merges = resource(
            move || {
                let Answer { root, incoming } = answer.get()?;
                let any = incoming.items.iter().any(|i| i.meets == Meets::Edits);
                any.then(|| Some((client.get()?, root, incoming)))?
            },
            |(client, root, of): (Client, PathBuf, Arc<Incoming>), _| async move {
                let asked = of.clone();
                let clean =
                    in_background(move |cancel| client.merges(&root, &asked, cancel)).await?;
                Ok(Merges {
                    of,
                    clean: Rc::new(clean.into_iter().collect()),
                })
            },
        );
        Loaded { answer, merges }
    }

    pub fn running(self) -> bool {
        self.stage
            .with(|s| matches!(s, Stage::Running { .. } | Stage::Stopping))
    }

    /// Another folder was opened.
    pub fn folder_changed(self) {
        self.asked.set(false);
        self.scope.set(".".to_owned());
        self.picked.set(None);
        self.stage.set(Stage::Idle);
    }

    /// The user asked to close the window. It waits for a running update.
    pub fn close_pressed(self) {
        if untracked(|| self.running()) {
            self.closing.set(true);
        }
    }
}

impl State {
    /// The server's answer for the folder that is open.
    pub fn incoming(self) -> Option<Arc<Incoming>> {
        self.loaded.answer_for(self.folder)
    }

    /// The incoming item whose diff shows, and the revision it is from.
    pub fn current_incoming(self) -> Option<(IncomingItem, u64)> {
        let incoming = self.incoming()?;
        let scope = self.update.scope.get();
        let mut items = incoming
            .items
            .iter()
            .filter(|i| is_in(&i.change.path, &scope));
        let first = items.clone().next();
        let picked = self.update.picked.get();
        let found = picked.and_then(|path| items.find(|i| i.change.path == path));
        Some((found.or(first)?.clone(), incoming.revision))
    }

    /// Shows the list, and asks the server for a new one.
    pub fn open_incoming(self) {
        batch(|| {
            self.tab.set(Tab::Incoming);
            if !untracked(|| self.update.running()) {
                self.update.stage.set(Stage::Idle);
            }
            self.ask_server();
        });
    }

    /// Asks the server what is new and who has locked what.
    pub fn ask_server(self) {
        if self.update.asked.get_untracked() {
            self.ask_again();
        } else {
            self.update.asked.set(true);
        }
    }

    /// Asks the server again, if it was asked before.
    pub fn ask_again(self) {
        self.loaded.answer.refetch();
    }

    fn start_update(self) {
        let update = self.update;
        let (Some(client), Some(incoming), Some(root)) =
            (self.client.get(), self.incoming(), self.folder.get())
        else {
            return;
        };
        let scope = update.scope.get();
        let items = incoming.items.iter();
        let total = items.filter(|i| is_in(&i.change.path, &scope)).count();
        let revision = incoming.revision;
        update.stage.set(Stage::Running {
            progress: UpdateProgress::default(),
            total,
        });
        let cancel = Cancel::default();
        update.cancel.replace(Some(cancel.clone()));
        let latest = Arc::new(Mutex::new(UpdateProgress::default()));
        let shown = latest.clone();
        let owner = update.owner.with(|owner| *owner);
        let window = self.window;
        owner.run(|| {
            let ticker = set_interval(TICK, move || {
                let progress = shown.lock().unwrap_or_else(PoisonError::into_inner).clone();
                if update
                    .stage
                    .with_untracked(|s| matches!(s, Stage::Running { .. }))
                {
                    update.stage.set(Stage::Running { progress, total });
                }
            });
            spawn(async move {
                // Not `in_background`: that ends `svn` when its future is dropped, and
                // nobody would clean up after it.
                let result = blocking(move || {
                    client.update(&root, &scope, &incoming, &cancel, &|progress| {
                        *latest.lock().unwrap_or_else(PoisonError::into_inner) = progress;
                    })
                })
                .await
                .unwrap_or_else(|e| Err(UpdateError::from(SvnError::Io(e.to_string()))));
                ticker.cancel();
                let closing = update.closing.get_untracked();
                // Then there is nothing the user has to read first.
                let fine = matches!(&result, Ok(updated) if updated.conflicts == 0 && updated.lost.is_empty())
                    || matches!(&result, Err(e) if e.problem == UpdateProblem::Stopped);
                // The user just said no, and is not asked again right away.
                let refused = matches!(&result, Err(e) if matches!(
                    e.problem,
                    UpdateProblem::Authentication | UpdateProblem::Certificate
                ));
                batch(|| {
                    update.closing.set(false);
                    update.stage.set(match result {
                        Ok(updated) => Stage::Done { updated, revision },
                        Err(error) => Stage::Failed(error),
                    });
                    self.snapshot.refetch();
                    if !refused {
                        self.ask_again();
                    }
                });
                if closing && fine && untracked(|| self.resolve.unfinished()) == 0 {
                    window.with(|window| window.close());
                }
            });
        });
    }

    fn stop_update(self) {
        self.update.stage.set(Stage::Stopping);
        self.update.cancel.with(|cancel| {
            if let Some(cancel) = cancel {
                cancel.cancel();
            }
        });
    }

    fn show_conflicts(self) {
        let conflict = self.snapshot.with(|s| {
            let mut changes = s?.changes.iter();
            let found = changes.find(|c| c.kind == ChangeKind::Conflicted)?;
            Some(found.path.clone())
        });
        batch(|| {
            self.filter.set(String::new());
            if conflict.is_some() {
                self.picked.set(conflict);
            }
            self.tab.set(Tab::Changes);
        });
    }

    /// What is known about `item` and the local changes: a few words, and whether they
    /// are a warning.
    pub fn meeting(self, item: &IncomingItem) -> Option<(&'static str, bool)> {
        Some(match item.meets {
            Meets::Nothing => return None,
            Meets::Conflict => ("Will conflict", true),
            Meets::Unresolved => ("In conflict", true),
            Meets::Edits => match self.merges_cleanly(&item.change.path) {
                Some(true) => ("Merges with yours", false),
                Some(false) => ("Will conflict", true),
                None if self.loaded.merges.loading() => ("Checking…", false),
                None => ("You changed it too", false),
            },
        })
    }

    fn merges_cleanly(self, path: &str) -> Option<bool> {
        let incoming = self.incoming()?;
        self.loaded.merges.with(|merges| {
            let merges = merges.filter(|m| Arc::ptr_eq(&m.of, &incoming))?;
            merges.clean.get(path).copied()
        })
    }
}

/// What the update button does, and what to know before.
#[derive(Clone, Default, PartialEq)]
struct Summary {
    items: usize,
    conflicts: usize,
    unresolved: usize,
    externals: bool,
    revision: u64,
}

pub fn panel(state: State) -> impl IntoElement {
    let update = state.update;
    let rows = computed(move || {
        let Some(incoming) = state.incoming() else {
            return Rc::new(Vec::new());
        };
        let scope = update.scope.get();
        let items = incoming.items.iter();
        Rc::new(
            items
                .filter(|i| is_in(&i.change.path, &scope))
                .cloned()
                .collect::<Vec<_>>(),
        )
    });
    let summary = computed(move || {
        let count = |warning: &str| {
            rows.with(|rows| {
                let notes = rows.iter().filter_map(|i| state.meeting(i));
                notes.filter(|(note, _)| *note == warning).count()
            })
        };
        state.incoming().map(|incoming| Summary {
            items: rows.with(|r| r.len()),
            conflicts: count("Will conflict"),
            unresolved: count("In conflict"),
            externals: incoming.externals,
            revision: incoming.revision,
        })
    });
    let current = computed(move || state.current_incoming().map(|(i, _)| i.change.path));
    let count = move || match summary.get() {
        _ if state.loaded.answer.loading() => "Asking the server…".to_owned(),
        None => String::new(),
        Some(summary) => match summary.items {
            0 => format!("Up to date at r{}", summary.revision),
            1 => format!("1 incoming change up to r{}", summary.revision),
            n => format!("{n} incoming changes up to r{}", summary.revision),
        },
    };
    view()
        .flex_1()
        .child(
            view()
                .p_3()
                .gap_2()
                .child(caption(count).text_xs().px_1())
                .child(scope(state)),
        )
        .child(
            list(
                move || rows.with(|r| r.len()),
                move |at| {
                    // `None` for a moment when the list gets shorter.
                    row(
                        state,
                        current,
                        computed(move || rows.with(|r| r.get(at.index()).cloned())),
                    )
                },
            )
            .estimated_item_size(px(ROW))
            .content_padding_x(px(8.0))
            .test_id("incoming")
            .flex_1(),
        )
        .child(footer(state, summary))
}

fn title(folder: &str) -> String {
    match folder {
        "." => "Whole working copy".to_owned(),
        folder => folder.to_owned(),
    }
}

/// Chooses the folder to update, among those with something new.
fn scope(state: State) -> impl IntoElement {
    let scope = state.update.scope;
    let folders = computed(move || {
        let chosen = scope.get();
        let mut folders = BTreeSet::from([chosen]);
        if let Some(incoming) = state.incoming() {
            for item in &incoming.items {
                let path = &item.change.path;
                for (end, _) in path.match_indices('/') {
                    if !folders.contains(&path[..end]) {
                        folders.insert(path[..end].to_owned());
                    }
                }
            }
        }
        folders.remove(".");
        let folders = folders.into_iter();
        std::iter::once(".".to_owned())
            .chain(folders)
            .collect::<Vec<_>>()
    });
    select()
        .items(move || {
            folders.with(|folders| {
                let folders = folders.iter();
                folders
                    .map(|f| SelectItem::new(f.clone(), title(f)))
                    .collect::<Vec<_>>()
            })
        })
        .value(move || SelectValue::from(scope.get()))
        .on_change(move |folder: &Option<SharedString>| {
            if let Some(folder) = folder {
                scope.set(folder.to_string());
            }
        })
        .searchable(move || folders.with(|f| f.len() > MANY_FOLDERS))
        .search_placeholder("Find a folder")
        .search_accessibility_label("Find a folder")
        .search_class("m-1 px-2 py-1 text-sm text-[#1b2033] dark:text-[#e7e9f3]")
        .disabled(move || state.update.running())
        .accessibility_label("What to update")
        .offset(px(4.0))
        .popup_class(
            "max-h-[360px] rounded-lg border border-[#e2e5ef] dark:border-[#262c3d] bg-[#ffffff] dark:bg-[#161a26] p-1 shadow-lg",
        )
        .item_class(
            "px-2 py-1.5 rounded text-sm text-[#1b2033] dark:text-[#e7e9f3] focus:bg-[#e9ebf5] dark:focus:bg-[#1e2333] selected:font-medium",
        )
        .trigger(
            view()
                .test_id("scope")
                .flex_row()
                .items_center()
                .gap_2()
                .px_3()
                .py(px(6.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border())
                .bg(palette::background())
                .hover(|s| s.bg(palette::hover()))
                .child(
                    text(move || title(&scope.get()))
                        .flex_1()
                        .text_sm()
                        .number_of_lines(1)
                        .text_overflow(EllipsizeMode::Middle),
                )
                .child(caption("▾").text_xs()),
        )
}

fn row(
    state: State,
    current: Memo<Option<String>>,
    item: Memo<Option<IncomingItem>>,
) -> impl IntoElement {
    let show = move |part: fn(&IncomingItem) -> String| {
        move || item.with(|i| i.as_ref().map(part).unwrap_or_default())
    };
    let letter_color = move || {
        item.with(|i| {
            i.as_ref()
                .map_or(palette::muted(), |i| palette::change(i.change.kind))
        })
    };
    let is_current = move || {
        item.with(|i| i.as_ref().map(|i| &i.change.path) == current.get().as_ref() && i.is_some())
    };
    let meeting = computed(move || item.with(|i| state.meeting(i.as_ref()?)));
    let label = move || {
        item.with(|i| {
            i.as_ref().map(|i| {
                let what = format!("Incoming {}, {}", i.change.path, i.change.kind.label());
                SharedString::from(match meeting.get() {
                    Some((note, _)) => format!("{what}, {note}"),
                    None => what,
                })
            })
        })
    };
    button()
        .on_press(move || {
            state
                .update
                .picked
                .set(item.get().map(|item| item.change.path));
        })
        .selected(is_current)
        .accessibility_label(label)
        .h(px(ROW))
        .flex_row()
        .items_center()
        .gap_3()
        .px_2()
        .rounded(px(6.0))
        .hover(|s| s.bg(palette::hover()))
        .bg(move || {
            if is_current() {
                palette::selected()
            } else {
                palette::panel()
            }
        })
        .child(
            text(show(|i| i.change.kind.letter().to_owned()))
                .w(px(16.0))
                .text_center()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .text_color(letter_color),
        )
        .child(
            view()
                .flex_1()
                .child(
                    text(show(|i| i.change.file_name().to_owned()))
                        .text_sm()
                        .number_of_lines(1),
                )
                .child(when(
                    move || {
                        item.with(|i| i.as_ref().is_some_and(|i| !i.change.folder().is_empty()))
                    },
                    move || {
                        text(show(|i| i.change.folder().to_owned()))
                            .text_xs()
                            .text_color(palette::muted())
                            .number_of_lines(1)
                            .text_overflow(EllipsizeMode::Middle)
                    },
                )),
        )
        .child(
            text(move || meeting.get().map_or("", |(note, _)| note))
                .text_xs()
                .text_color(move || match meeting.get() {
                    Some((_, true)) => palette::deleted(),
                    _ => palette::muted(),
                }),
        )
}

fn footer(state: State, summary: Memo<Option<Summary>>) -> impl IntoElement {
    let update = state.update;
    let with = move |read: fn(&Summary) -> usize| summary.with(|s| s.as_ref().map_or(0, read));
    let ready = computed(move || {
        with(|s| s.items) > 0
            && !state.busy()
            // The list may be about to change.
            && !state.loaded.answer.loading()
    });
    let start = move || {
        if ready.get_untracked() {
            state.start_update();
        }
    };
    view()
        .p_3()
        .gap_2()
        .border_t_1()
        .border_color(palette::border())
        .child(when(
            move || with(|s| s.conflicts) > 0,
            move || {
                note(
                    move || {
                        let what = match with(|s| s.conflicts) {
                            1 => "1 item will conflict.".to_owned(),
                            n => format!("{n} items will conflict."),
                        };
                        format!(
                            "{what} Your version is kept, and you choose what to take after the update."
                        )
                    },
                    palette::deleted(),
                )
            },
        ))
        .child(when(
            move || with(|s| s.unresolved) > 0,
            move || {
                note(
                    move || match with(|s| s.unresolved) {
                        1 => "1 item is in conflict already, so it is left out.".to_owned(),
                        n => format!("{n} items are in conflict already, so they are left out."),
                    },
                    palette::muted(),
                )
            },
        ))
        .child(dynamic(move || {
            taken(state).map_or_else(
                || view().into_element(),
                |words| {
                    note(move || words.clone(), palette::deleted())
                        .test_id("taken-locks")
                        .into_element()
                },
            )
        }))
        .child(when(
            move || summary.with(|s| s.as_ref().is_some_and(|s| s.externals)),
            || note(|| "Externals are left alone.".to_owned(), palette::muted()),
        ))
        .child(dynamic(move || match update.stage.get() {
            Stage::Idle => view().into_element(),
            Stage::Running { .. } | Stage::Stopping => progress(update).into_element(),
            Stage::Done { updated, revision } => done(state, updated, revision).into_element(),
            Stage::Failed(error) => failed(state, error, start).into_element(),
        }))
        .child(dynamic(move || {
            if update.running() {
                action("Stop", false, move || state.stop_update())
                    .disabled(move || update.stage.with(|s| *s == Stage::Stopping))
                    .test_id("stop")
                    .into_element()
            } else {
                let label = move || {
                    let revision = summary.with(|s| s.as_ref().map(|s| s.revision));
                    match (revision, update.scope.get().as_str()) {
                        (None, _) => "Update".to_owned(),
                        (Some(to), ".") => format!("Update to r{to}"),
                        (Some(to), folder) => format!("Update {folder} to r{to}"),
                    }
                };
                action(label, true, start)
                    .disabled(move || !ready.get())
                    .test_id("update")
                    .into_element()
            }
        }))
}

/// What the server says happened to locks of this working copy.
fn taken(state: State) -> Option<String> {
    let mut lines: Vec<String> = state.locks.with(|marks| {
        let lines = marks.iter().filter_map(|(path, mark)| match mark {
            Mark::Taken(locked) => Some(format!(
                "{} took over your lock on {path}.",
                locked.lock.owner
            )),
            Mark::Broken => Some(format!("Your lock on {path} was broken.")),
            _ => None,
        });
        lines.collect()
    });
    lines.sort();
    let more = lines.len().saturating_sub(3);
    lines.truncate(3);
    if more > 0 {
        lines.push(format!("And {more} more, in Locks."));
    }
    (!lines.is_empty()).then(|| lines.join(" "))
}

fn progress(update: Update) -> impl IntoElement {
    let how_far = move || {
        update.stage.with(|s| match s {
            Stage::Running { progress, total } if progress.done > 0 => {
                format!("{} of {total}", progress.done.min(*total))
            }
            Stage::Running { .. } => "Starting…".to_owned(),
            _ => "Stopping, and cleaning up…".to_owned(),
        })
    };
    let path = move || {
        update.stage.with(|s| match s {
            Stage::Running { progress, .. } => progress.path.clone(),
            _ => String::new(),
        })
    };
    view()
        .gap_1()
        .child(note(how_far, palette::accent()).tabular_nums())
        .child(
            note(path, palette::muted())
                .number_of_lines(1)
                .text_overflow(EllipsizeMode::Middle),
        )
        .child(when(
            move || update.closing.get(),
            || {
                note(
                    || "Ultra SVN closes when the update is done.".to_owned(),
                    palette::muted(),
                )
            },
        ))
}

/// What happened to locks of this working copy, in words.
fn lost(paths: &[String]) -> Option<String> {
    let (what, it) = match paths.len() {
        0 => return None,
        1 => ("Your lock on", "it"),
        _ => ("Your locks on", "them"),
    };
    Some(format!(
        "{what} {} ended: someone took {it} over or broke {it}. Your changes are still here. Lock again before you go on with your work, or talk to whoever has {it} now.",
        locks::named(paths)
    ))
}

fn done(state: State, updated: Updated, revision: u64) -> impl IntoElement {
    let lost = lost(&updated.lost);
    let conflicts = match updated.conflicts {
        0 => None,
        1 => Some("There is 1 conflict, marked in Changes.".to_owned()),
        n => Some(format!("There are {n} conflicts, marked in Changes.")),
    };
    let skipped = match updated.skipped {
        0 => None,
        1 => Some("1 item was left out, because it is in conflict already.".to_owned()),
        n => Some(format!(
            "{n} items were left out, because they are in conflict already."
        )),
    };
    let any = conflicts.is_some();
    view()
        .gap_1()
        .child(
            text(format!("Updated to revision {revision}"))
                .test_id("updated")
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::added()),
        )
        .children(conflicts.map(|words| note(move || words.clone(), palette::deleted())))
        .children(skipped.map(|words| note(move || words.clone(), palette::muted())))
        .children(lost.map(|words| {
            view()
                .gap_2()
                .child(note(move || words.clone(), palette::deleted()).test_id("lost-locks"))
                .child(action("Locks…", false, move || state.open_locks()))
        }))
        .children(any.then(|| action("Show conflicts", false, move || state.show_conflicts())))
}

fn failed(
    state: State,
    error: UpdateError,
    again: impl Fn() + Clone + 'static,
) -> impl IntoElement {
    let color = if error.problem == UpdateProblem::Stopped {
        palette::muted()
    } else {
        palette::deleted()
    };
    // Subversion's own words only ask for the cleanup that the button does.
    let locked = error.problem == UpdateProblem::WorkingCopyLocked;
    let detail = (!locked && !error.detail.is_empty()).then(|| words(error.detail));
    view()
        .gap_1()
        .child(
            text(error.problem.explanation())
                .test_id("update-error")
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color),
        )
        .children(detail)
        .children(
            matches!(
                error.problem,
                UpdateProblem::WorkingCopyLocked | UpdateProblem::NotCleaned
            )
            .then(|| {
                // Only to what was shown: the server may have more by now.
                let revision = untracked(|| state.incoming()).map(|i| i.revision);
                tools::clean_up_button(state, "Clean up and update", move || {
                    let now = untracked(|| state.incoming()).map(|i| i.revision);
                    if now == revision {
                        state.start_update();
                    }
                })
            }),
        )
        .children(prompts::other_sign_in(state, error.problem, again))
}

/// What shows beside the list while there is nothing in it to show.
pub fn nothing(state: State) -> AnyElement {
    let answer = state.loaded.answer;
    if answer.loading() {
        return super::centered()
            .child(caption("Asking the server…"))
            .child(action("Cancel", false, move || {
                batch(|| {
                    state.update.asked.set(false);
                    state.tab.set(Tab::Changes);
                });
            }))
            .into_element();
    }
    if let Some(error) = answer.error() {
        return super::centered()
            .child(
                text("Ultra SVN can't show what is new")
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                caption(error.problem.explanation())
                    .test_id("incoming-error")
                    .text_center()
                    .max_w(px(520.0)),
            )
            .child(
                caption(error.detail)
                    .text_xs()
                    .text_center()
                    .max_w(px(520.0)),
            )
            .child(super::main_button("Try again", move || state.ask_again()))
            .children(prompts::other_sign_in(state, error.problem, move || {
                state.ask_again();
            }))
            .into_element();
    }
    super::centered()
        .child(
            text(move || match state.update.scope.get().as_str() {
                "." => "Nothing new on the server".to_owned(),
                folder => format!("Nothing new in {folder}"),
            })
            .text_lg()
            .font_weight(FontWeight::SEMIBOLD),
        )
        .child(caption(move || match state.update.scope.get().as_str() {
            "." => "This working copy has everything.".to_owned(),
            _ => "Other folders may have something.".to_owned(),
        }))
        .into_element()
}
