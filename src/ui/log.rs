//! The history of the working copy, a folder or a file: its revisions, and what each of
//! them changed. It only reads.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use nsh_base::{SelectItem, SelectValue, button, resizable_panel, select, v_resizable};
use nsh_core::{
    EllipsizeMode,
    element::{Owner, Spawned, Stored},
    prelude::*,
};

use super::{
    Client, State, Tab, action, caption, centered,
    commit::{note, words},
    in_background, main_button, palette, prompts,
};
use crate::{
    svn::{
        Change, ChangeKind, LogPart, LogSource, Revision, SvnError, Touched, TouchedItems,
        UpdateError,
    },
    when::Moment,
};

const ROW: f32 = 44.0;
/// How many revisions are read at a time.
const PART: usize = 200;
/// How often the list on screen follows what arrives.
const TICK: Duration = Duration::from_millis(100);
/// How many of the local changes the picker offers.
const OFFERED: usize = 200;
/// More places than this get a search field.
const MANY: usize = 12;

// What the picker offers besides paths. No path holds these characters.
const CHOOSE_FILE: &str = "file:?";
const CHOOSE_FOLDER: &str = "folder:?";
const ELSEWHERE: &str = "elsewhere:?";

/// What the log is about.
#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    /// A path from the folder that is open.
    Here(String),
    /// An item of the repository, which may not be in the working copy.
    There(LogSource),
}

impl Place {
    fn title(&self) -> String {
        match self {
            Place::Here(path) if path == "." => "Whole working copy".to_owned(),
            Place::Here(path) => path.clone(),
            Place::There(source) => format!("^/{}", source.path),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Stage {
    Loading,
    Stopped,
    Done,
    /// The item was never committed.
    Nothing,
    /// The chosen file is not in the folder that is open.
    Outside,
    Failed(UpdateError),
}

/// The files of one revision.
#[derive(Clone)]
struct Files {
    source: LogSource,
    revision: u64,
    found: Arc<TouchedItems>,
}

/// The log being looked at. Every part is a handle, as in [`State`].
#[derive(Clone, Copy)]
pub struct Log {
    /// The user wanted to see it for this folder. The server is never asked before.
    asked: Signal<bool>,
    place: Signal<Place>,
    source: Signal<Option<LogSource>>,
    /// The revisions that were read, the newest first.
    revisions: Signal<Vec<Arc<Revision>>>,
    part: Signal<LogPart>,
    stage: Signal<Stage>,
    picked: Signal<Option<u64>>,
    /// The path of the picked file in the revision.
    picked_file: Signal<Option<String>>,
    /// Ending these ends `svn`.
    tasks: Stored<Vec<Spawned<()>>>,
    /// The app's owner: the log goes on while another tab shows.
    owner: Stored<Owner>,
}

impl Log {
    pub fn new() -> Log {
        Log {
            asked: signal(false),
            place: signal(Place::Here(".".to_owned())),
            source: signal(None),
            revisions: signal(Vec::new()),
            part: signal(LogPart::default()),
            stage: signal(Stage::Done),
            picked: signal(None),
            picked_file: signal(None),
            tasks: stored(Vec::new()),
            owner: stored(Owner::current()),
        }
    }

    /// Another folder was opened.
    pub fn folder_changed(self) {
        self.end();
        self.asked.set(false);
        self.show(Place::Here(".".to_owned()));
    }

    /// Forgets what was read, for `place`.
    fn show(self, place: Place) {
        self.place.set(place);
        self.source.set(None);
        self.revisions.set(Vec::new());
        self.part.set(LogPart::default());
        self.stage.set(Stage::Done);
        self.picked.set(None);
        self.picked_file.set(None);
    }

    fn end(self) {
        for task in self.tasks.replace(Vec::new()) {
            task.cancel();
        }
    }

    fn loading(self) -> bool {
        self.stage.with(|s| *s == Stage::Loading)
    }

    /// The revision whose files show.
    fn current(self) -> Option<Arc<Revision>> {
        let picked = self.picked.get();
        self.revisions.with(|all| {
            let found = picked.and_then(|n| all.iter().find(|r| r.number == n));
            found.or(all.first()).cloned()
        })
    }
}

/// What was loaded for [`Log`].
#[derive(Clone, Copy)]
pub struct Loaded {
    files: Resource<Files, UpdateError>,
}

/// Loads the files of the revision that is picked, once `tab` shows the log.
pub fn load(log: Log, client: Resource<Client, SvnError>, tab: Signal<Tab>) -> Loaded {
    // A part that arrives doesn't change it, so it doesn't load the files again.
    let wanted = computed(move || {
        (tab.get() == Tab::Log)
            .then(|| Some((log.source.get()?, log.current()?.number)))
            .flatten()
    });
    Loaded {
        files: resource(
            move || Some((client.get()?, wanted.get()?)),
            |(client, (source, revision)): (Client, (LogSource, u64)), _| async move {
                in_background(move |cancel| {
                    let found = Arc::new(client.touched(&source, revision, cancel)?);
                    Ok::<_, UpdateError>(Files {
                        source,
                        revision,
                        found,
                    })
                })
                .await
            },
        ),
    }
}

impl State {
    /// Shows the log, and reads its newest revisions again.
    pub fn open_log(self) {
        batch(|| {
            self.tab.set(Tab::Log);
            self.log.asked.set(true);
            self.read_log(false);
        });
    }

    /// Shows the log of `place`.
    pub fn open_log_of(self, place: Place) {
        batch(|| {
            self.log.end();
            self.log.show(place);
            self.open_log();
        });
    }

    /// Reads the log again, if it was read before.
    pub fn refresh_log(self) {
        if self.log.asked.get_untracked() {
            self.read_log(false);
        }
    }

    /// Reads the next part, or the newest one again. What shows stays until then.
    fn read_log(self, older: bool) {
        let log = self.log;
        log.end();
        let (Some(client), Some(root)) = untracked(|| (self.client.get(), self.folder.get()))
        else {
            return;
        };
        let place = log.place.get_untracked();
        let (after, shown) = log
            .revisions
            .with_untracked(|all| (all.last().map(|r| r.number), all.len()));
        let after = after.filter(|_| older);
        // As many as there were, so the one that is picked stays.
        let limit = if older { PART } else { shown.max(PART) };
        let known = log.source.get_untracked().filter(|_| older);
        log.stage.set(Stage::Loading);

        let arrived = Arc::new(Mutex::new(Vec::new()));
        let source = Arc::new(Mutex::new(None));
        let (to, to_source) = (arrived.clone(), source.clone());
        // The first ones that arrive take the place of the old list.
        // Not a signal: the button that was pressed owns those, and it is about to go.
        let replace = Rc::new(Cell::new(!older));
        let first = replace.clone();
        let take = move || {
            let lock = |e: PoisonError<_>| e.into_inner();
            let new = std::mem::take(&mut *arrived.lock().unwrap_or_else(lock));
            batch(|| {
                if let Some(source) = source.lock().unwrap_or_else(PoisonError::into_inner).take() {
                    log.source.set(Some(source));
                }
                if !new.is_empty() {
                    let replace = first.replace(false);
                    log.revisions.update(|all| {
                        if replace {
                            all.clear();
                        }
                        all.extend(new);
                    });
                }
            });
        };
        let owner = log.owner.with(|owner| *owner);
        let tasks = owner.run(|| {
            let tick = take.clone();
            let ticker = set_interval(TICK, tick);
            let reader = spawn(async move {
                let result = in_background(move |cancel| {
                    let source = match (known, place) {
                        (Some(source), _) | (None, Place::There(source)) => Some(source),
                        (None, Place::Here(path)) => client.log_source(&root, &path, cancel)?,
                    };
                    let Some(source) = source else {
                        return Ok(None);
                    };
                    *to_source.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(source.clone());
                    let part = client.log(&source, after, limit, cancel, &mut |revision| {
                        let mut to = to.lock().unwrap_or_else(PoisonError::into_inner);
                        to.push(Arc::new(revision));
                    })?;
                    Ok::<_, UpdateError>(Some(part))
                })
                .await;
                batch(|| {
                    take();
                    let stage = match result {
                        Ok(Some(part)) => {
                            // Nothing arrived that would have taken its place.
                            if replace.replace(false) {
                                log.revisions.set(Vec::new());
                            }
                            let gone = part.gone || (older && log.part.get_untracked().gone);
                            log.part.set(LogPart { gone, ..part });
                            Stage::Done
                        }
                        Ok(None) => {
                            log.revisions.set(Vec::new());
                            Stage::Nothing
                        }
                        Err(error) => {
                            // Only some of the new list is there, or none of it.
                            let some = log.revisions.with_untracked(|all| !all.is_empty());
                            log.part.update(|part| part.more = some);
                            Stage::Failed(error)
                        }
                    };
                    log.stage.set(stage);
                });
                log.tasks.with(|tasks| {
                    if !tasks.is_empty() {
                        tasks.swap_remove(0).cancel();
                    }
                });
            });
            vec![ticker, reader]
        });
        log.tasks.replace(tasks);
    }

    fn stop_log(self) {
        let log = self.log;
        batch(|| {
            log.end();
            log.stage.set(Stage::Stopped);
            log.part.update(|part| part.more = true);
        });
    }

    /// Asks for a file or a folder, and shows its log.
    fn choose_place(self, folder: bool) {
        let Some(root) = self.folder.get_untracked() else {
            return;
        };
        // The picker closes before the dialog does.
        let owner = self.log.owner.with(|owner| *owner);
        owner.run(|| {
            spawn(async move {
                let dialog = file_dialog().button_label("Show log").directory(&root);
                let chosen = if folder {
                    dialog.open_folder().await
                } else {
                    dialog.open_file().await
                };
                match chosen {
                    Ok(Some(path)) => match inside(&root, &path) {
                        Some(path) => self.open_log_of(Place::Here(path)),
                        None => batch(|| {
                            self.log.end();
                            self.log.show(Place::Here(path.display().to_string()));
                            self.log.stage.set(Stage::Outside);
                        }),
                    },
                    Ok(None) => {}
                    Err(error) => log::warn!("no file dialog: {error}"),
                }
            })
        });
    }

    /// The files of the revision that is picked, unless they couldn't be read.
    fn files(self) -> Option<Files> {
        let files = self.log_loaded.files;
        if files.with_error(|e| e.is_some()) {
            return None;
        }
        let found = files.get()?;
        // Those of another log are not shown while this one loads.
        (self.log.source.get().as_ref() == Some(&found.source)
            && self.log.revisions.with(|all| !all.is_empty()))
        .then_some(found)
    }

    /// The file whose diff shows, with its revision and the log it is from.
    pub fn current_touched(self) -> Option<(Touched, u64, LogSource)> {
        let Files {
            source,
            revision,
            found,
        } = self.files()?;
        let picked = self.log.picked_file.get();
        let items = &found.items;
        let first = || {
            let mut inside = items.iter().filter(|i| is_under(&i.path, &source.path));
            found
                .own
                .map(|at| &items[at])
                // What a move left behind says less than where it went.
                .or_else(|| {
                    let mut files = inside.clone().filter(|i| !i.folder);
                    let gone = |i: &&Touched| i.kind == ChangeKind::Deleted;
                    files.clone().find(|i| !gone(i)).or_else(|| files.next())
                })
                .or_else(|| inside.next())
                .or(items.first())
        };
        let item = picked
            .and_then(|path| items.iter().find(|i| i.path == path))
            .or_else(first)?;
        Some((item.clone(), revision, source))
    }
}

impl State {
    /// The log of `item` in `revision`, unless that is what shows already.
    pub fn place_of(self, item: &Touched, revision: u64, source: &LogSource) -> Option<Place> {
        let own = self.files().is_some_and(|files| {
            let own = files.found.own.map(|at| &files.found.items[at]);
            !source.folder && own == Some(item)
        });
        let same = source.folder && item.folder && item.path == source.path;
        (!own && !same).then(|| Place::There(source.of(item, revision)))
    }
}

/// Whether an item of this kind was ever committed.
pub fn has_history(change: &Change) -> bool {
    match change.kind {
        ChangeKind::Unversioned | ChangeKind::BesideConflict | ChangeKind::Obstructed => false,
        ChangeKind::Added => change.copied,
        _ => true,
    }
}

/// Whether `path` is in `folder` of the repository; the top is empty.
fn is_under(path: &str, folder: &str) -> bool {
    folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// `path` from `root`, if it is in there, however the two are spelled.
fn inside(root: &Path, path: &Path) -> Option<String> {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| PathBuf::from(path));
    let path = path
        .strip_prefix(root)
        .map(Path::to_path_buf)
        .or_else(|_| real(path).strip_prefix(real(root)).map(Path::to_path_buf))
        .ok()?;
    let path = path.to_str()?.replace('\\', "/");
    Some(if path.is_empty() { ".".into() } else { path })
}

pub fn panel(state: State) -> impl IntoElement {
    let log = state.log;
    let current = computed(move || log.current().map(|r| r.number));
    let count = move || {
        let (count, oldest) = log
            .revisions
            .with(|all| (all.len(), all.last().map_or(0, |r| r.number)));
        match (count, log.part.get().more || log.loading()) {
            (0, _) if log.loading() => "Asking the server…".to_owned(),
            (0, _) => String::new(),
            (1, false) => "1 revision".to_owned(),
            (n, false) => format!("{n} revisions"),
            (1, true) => format!("1 revision, back to r{oldest}"),
            (n, true) => format!("{n} revisions, back to r{oldest}"),
        }
    };
    let revisions = view()
        .flex_1()
        .child(
            view()
                .p_3()
                .gap_2()
                .child(caption(count).text_xs().px_1().test_id("log-count"))
                .child(picker(state)),
        )
        .child(
            list(
                move || log.revisions.with(|all| all.len()),
                move |at| {
                    revision_row(
                        log,
                        current,
                        computed(move || log.revisions.with(|all| all.get(at.index()).cloned())),
                    )
                },
            )
            .estimated_item_size(px(ROW))
            .content_padding_x(px(8.0))
            .test_id("log")
            .flex_1(),
        )
        .child(footer(state));
    v_resizable()
        .flex_1()
        .handle_style(|s| s.bg(palette::border()))
        .handle_accessibility_label("Resize the list of files")
        .child(
            resizable_panel()
                // At least one revision stays in sight in a low window.
                .size_range(px(200.0)..px(4000.0))
                .child(revisions),
        )
        .child(
            resizable_panel()
                .size(px(240.0))
                .size_range(px(96.0)..px(560.0))
                .child(files(state)),
        )
}

/// Chooses what the log is about, among what changed here or from a dialog.
fn picker(state: State) -> impl IntoElement {
    let log = state.log;
    let title = move || log.place.with(Place::title);
    let changed = computed(move || {
        let changes = state.snapshot.get().map(|s| s.changes).unwrap_or_default();
        let known = changes.iter().filter(|c| has_history(c) && c.path != ".");
        known
            .take(OFFERED)
            .map(|c| c.path.clone())
            .collect::<Vec<_>>()
    });
    let value = move || {
        log.place.with(|place| match place {
            Place::Here(path) => path.clone(),
            Place::There(_) => ELSEWHERE.to_owned(),
        })
    };
    let items = move || {
        let value = value();
        let mut items = vec![
            SelectItem::new(".".to_owned(), "Whole working copy".to_owned()),
            SelectItem::new(CHOOSE_FILE.to_owned(), "Choose a file…".to_owned()),
            SelectItem::new(CHOOSE_FOLDER.to_owned(), "Choose a folder…".to_owned()),
        ];
        changed.with(|changed| {
            if value != "." && !changed.contains(&value) {
                items.push(SelectItem::new(value.clone(), title()));
            }
            items.extend(
                changed
                    .iter()
                    .map(|p| SelectItem::new(p.clone(), p.clone())),
            );
        });
        items
    };
    select()
        .items(items)
        .value(move || SelectValue::from(value()))
        .on_change(move |chosen: &Option<SharedString>| match chosen.as_deref() {
            Some(CHOOSE_FILE) => state.choose_place(false),
            Some(CHOOSE_FOLDER) => state.choose_place(true),
            Some(ELSEWHERE) | None => {}
            Some(path) => state.open_log_of(Place::Here(path.to_owned())),
        })
        .searchable(move || changed.with(|c| c.len() > MANY))
        .search_placeholder("Find a changed file")
        .search_accessibility_label("Find a changed file")
        .search_class("m-1 px-2 py-1 text-sm text-[#1b2033] dark:text-[#e7e9f3]")
        .accessibility_label("What to show the log of")
        .offset(px(4.0))
        .popup_class(
            "max-h-[360px] rounded-lg border border-[#e2e5ef] dark:border-[#262c3d] bg-[#ffffff] dark:bg-[#161a26] p-1 shadow-lg",
        )
        .item_class(
            "px-2 py-1.5 rounded text-sm text-[#1b2033] dark:text-[#e7e9f3] focus:bg-[#e9ebf5] dark:focus:bg-[#1e2333] selected:font-medium",
        )
        .trigger(
            view()
                .test_id("log-place")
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
                    text(title)
                        .flex_1()
                        .text_sm()
                        .number_of_lines(1)
                        .text_overflow(EllipsizeMode::Middle),
                )
                .child(caption("▾").text_xs()),
        )
}

/// The first line of the message, or what to say instead.
fn summary(revision: &Revision) -> String {
    match revision.message.lines().next() {
        Some(line) => line.to_owned(),
        None if is_hidden(revision) => "Not visible to you".to_owned(),
        None => "No message".to_owned(),
    }
}

/// The server's rules keep this one from the user.
fn is_hidden(revision: &Revision) -> bool {
    revision.author.is_empty() && revision.date.is_empty()
}

/// Such as `r12 · Ana · today 09:14`, without what is not known.
fn about(revision: &Revision, date: impl Fn(Moment) -> String) -> String {
    let author = Some(revision.author.clone()).filter(|a| !a.is_empty());
    let date = Moment::parse(&revision.date).map(date);
    [Some(format!("r{}", revision.number)), author, date]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ·  ")
}

/// The part of a row that both lists share.
fn row(is_current: impl Fn() -> bool + Copy + 'static) -> nsh_base::ButtonElement {
    button()
        .selected(is_current)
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
}

fn small(content: impl Fn() -> String + 'static) -> Text {
    text(content)
        .text_xs()
        .text_color(palette::muted())
        .number_of_lines(1)
}

fn revision_row(
    log: Log,
    current: Memo<Option<u64>>,
    revision: Memo<Option<Arc<Revision>>>,
) -> impl IntoElement {
    let show = move |part: fn(&Revision) -> String| {
        move || revision.with(|r| r.as_deref().map(part).unwrap_or_default())
    };
    let is_current =
        move || revision.with(|r| r.as_ref().map(|r| r.number) == current.get() && r.is_some());
    let short = |r: &Revision| about(r, |date| date.short(Moment::now()));
    row(is_current)
        .on_press(move || {
            batch(|| {
                log.picked.set(revision.get().map(|r| r.number));
                log.picked_file.set(None);
            });
        })
        .accessibility_label(move || {
            revision.with(|r| {
                let r = r.as_deref()?;
                Some(SharedString::from(format!(
                    "Revision {}, {}",
                    r.number,
                    summary(r)
                )))
            })
        })
        .child(
            view()
                .flex_1()
                .child(
                    text(show(summary))
                        .text_sm()
                        .number_of_lines(1)
                        .text_color(move || {
                            let bare = revision
                                .with(|r| r.as_deref().is_some_and(|r| r.message.is_empty()));
                            if bare {
                                palette::muted()
                            } else {
                                palette::foreground()
                            }
                        }),
                )
                .child(small(show(short)).tabular_nums()),
        )
}

fn footer(state: State) -> impl IntoElement {
    let log = state.log;
    let any = computed(move || log.revisions.with(|all| !all.is_empty()));
    // What fails before there is a list shows beside it.
    let failed = computed(move || match log.stage.get() {
        Stage::Failed(error) if any.get() => Some(error),
        _ => None,
    });
    let gone = computed(move || {
        let peg = log.source.with(|s| s.as_ref().map(|s| s.peg));
        peg.filter(|_| any.get() && log.part.get().gone)
    });
    let shown = computed(move || log.loading() || any.get() && log.part.get().more);
    view()
        .child(when(
            move || gone.get().is_some(),
            move || {
                note(
                    move || {
                        let peg = gone.get().unwrap_or_default();
                        format!("This is gone from the newest revision. The log begins at r{peg}.")
                    },
                    palette::muted(),
                )
                .px_4()
                .pt_2()
            },
        ))
        .child(dynamic(move || match failed.get() {
            Some(error) => view()
                .px_4()
                .pt_2()
                .gap_1()
                .child(
                    text(error.problem.explanation())
                        .test_id("log-more-error")
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::deleted()),
                )
                .child(words(error.detail))
                .into_element(),
            None => view().into_element(),
        }))
        .child(when(
            move || shown.get(),
            move || {
                view().p_3().child(dynamic(move || {
                    if log.loading() {
                        action("Stop", false, move || state.stop_log())
                            .test_id("stop-log")
                            .into_element()
                    } else {
                        action(format!("Load {PART} more"), false, move || {
                            state.read_log(true);
                        })
                        .test_id("more-log")
                        .into_element()
                    }
                }))
            },
        ))
}

/// The files of the revision that is picked.
fn files(state: State) -> impl IntoElement {
    let loaded = state.log_loaded.files;
    let found = computed(move || state.files().map(|f| (f.revision, f.found)));
    let current = computed(move || state.current_touched().map(|(item, ..)| item.path));
    let count = move || {
        found.with(|found| match found {
            None if loaded.loading() => "Reading the files…".to_owned(),
            None => String::new(),
            Some((revision, found)) => match found.items.len() {
                1 => format!("1 change in r{revision}"),
                n => format!("{n} changes in r{revision}"),
            },
        })
    };
    view()
        .flex_1()
        .child(
            view()
                .px_3()
                .pt_3()
                .pb_2()
                .child(caption(count).text_xs().px_1().test_id("log-files")),
        )
        .child(
            list(
                move || found.with(|f| f.as_ref().map_or(0, |(_, f)| f.items.len())),
                move |at| {
                    file_row(
                        state.log,
                        current,
                        computed(move || {
                            found.with(|f| f.as_ref()?.1.items.get(at.index()).cloned())
                        }),
                    )
                },
            )
            .estimated_item_size(px(ROW))
            .content_padding_x(px(8.0))
            .flex_1(),
        )
}

fn file_row(
    log: Log,
    current: Memo<Option<String>>,
    item: Memo<Option<Touched>>,
) -> impl IntoElement {
    let show = move |part: fn(&Touched) -> String| {
        move || item.with(|i| i.as_ref().map(part).unwrap_or_default())
    };
    let is_current =
        move || item.with(|i| i.is_some() && i.as_ref().map(|i| &i.path) == current.get().as_ref());
    let color = move || {
        item.with(|i| {
            i.as_ref()
                .map_or(palette::muted(), |i| palette::change(i.kind))
        })
    };
    // Where it came from says more than where it is.
    let below = |i: &Touched| match &i.from {
        Some(from) => format!("from {from}"),
        None => i.parent().to_owned(),
    };
    row(is_current)
        .on_press(move || log.picked_file.set(item.get().map(|i| i.path)))
        .accessibility_label(move || {
            item.with(|i| {
                let i = i.as_ref()?;
                Some(SharedString::from(format!(
                    "In revision {}, {}",
                    i.path,
                    how(i)
                )))
            })
        })
        .child(
            text(show(|i| i.kind.letter().to_owned()))
                .w(px(16.0))
                .text_center()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .text_color(color),
        )
        .child(
            view()
                .flex_1()
                .child(
                    text(show(|i| i.file_name().to_owned()))
                        .text_sm()
                        .number_of_lines(1),
                )
                .child(when(
                    move || item.with(|i| i.as_ref().is_some_and(|i| !below(i).is_empty())),
                    move || small(show(below)).text_overflow(EllipsizeMode::Middle),
                )),
        )
}

/// What a revision did to `item`, in a word.
fn how(item: &Touched) -> &'static str {
    match item {
        Touched {
            moved: true,
            kind: ChangeKind::Added,
            ..
        } => "Moved",
        Touched {
            from: Some(_),
            kind: ChangeKind::Added,
            ..
        } => "Copied",
        item => item.kind.label(),
    }
}

/// What the diff's header says about `item`.
pub fn detail(item: &Touched, revision: u64) -> String {
    let from = item.from.as_deref();
    let from = from.map_or_else(String::new, |from| format!(" from {from}"));
    let more = if item.properties && item.kind != ChangeKind::Properties {
        ", properties changed too"
    } else {
        ""
    };
    format!("{}{from} in r{revision}{more}", how(item))
}

/// The whole message of the revision, above the diff.
pub fn message(state: State) -> impl IntoElement {
    let current = computed(move || state.log.current());
    let title = move || current.with(|r| r.as_deref().map(summary).unwrap_or_default());
    let rest = computed(move || {
        current.with(|r| {
            let (_, rest) = r.as_ref()?.message.split_once('\n')?;
            Some(rest.trim().to_owned()).filter(|rest| !rest.is_empty())
        })
    });
    let about = move || {
        current.with(|r| {
            r.as_deref()
                .map(|r| about(r, Moment::long))
                .unwrap_or_default()
        })
    };
    when(
        move || state.tab.get() == Tab::Log && current.with(Option::is_some),
        move || {
            view()
                .px_4()
                .py_3()
                .gap_1()
                .border_b_1()
                .border_color(palette::border())
                .child(
                    text(title)
                        .selectable(true)
                        .test_id("log-title")
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(dynamic(move || match rest.get() {
                    Some(rest) => scroll()
                        .max_h(px(120.0))
                        .child(text(rest).selectable(true).text_sm())
                        .into_element(),
                    None => view().into_element(),
                }))
                .child(small(about).tabular_nums())
        },
    )
}

fn title(content: &'static str) -> Text {
    text(content).text_xl().font_weight(FontWeight::SEMIBOLD)
}

/// What shows beside the list while there is no diff to show.
pub fn nothing(state: State) -> AnyElement {
    let log = state.log;
    let failure = |name: &'static str, error: UpdateError, again: Rc<dyn Fn()>| {
        let retry = again.clone();
        centered()
            .child(title(name))
            .child(
                caption(error.problem.explanation())
                    .test_id("log-error")
                    .text_center()
                    .max_w(px(520.0)),
            )
            .child(
                caption(error.detail)
                    .text_xs()
                    .text_center()
                    .max_w(px(520.0)),
            )
            .child(main_button("Try again", move || retry()))
            .children(prompts::other_sign_in(state, error.problem, move || {
                again()
            }))
            .into_element()
    };
    if log.revisions.with(|all| !all.is_empty()) {
        let files = state.log_loaded.files;
        return match files.error() {
            Some(error) => failure(
                "Ultra SVN can't show this revision",
                error,
                Rc::new(move || files.refetch()),
            ),
            None if files.loading() => centered()
                .child(caption("Reading the files…"))
                .into_element(),
            None => centered()
                .child(caption("This revision shows no changes."))
                .into_element(),
        };
    }
    match log.stage.get() {
        Stage::Loading => centered()
            .child(caption("Asking the server…"))
            .into_element(),
        Stage::Failed(error) => failure(
            "Ultra SVN can't show the log",
            error,
            Rc::new(move || state.read_log(false)),
        ),
        Stage::Stopped => centered()
            .child(caption("Stopped before anything arrived."))
            .child(main_button("Try again", move || state.read_log(false)))
            .into_element(),
        Stage::Outside => centered()
            .child(title("That is somewhere else"))
            .child(caption(
                "Choose something in the folder that is open, or open its working copy first.",
            ))
            .into_element(),
        Stage::Nothing => centered()
            .child(title("No history yet"))
            .child(caption("This was never committed."))
            .into_element(),
        Stage::Done => centered()
            .child(title("No revisions yet"))
            .child(caption("Nothing was committed to this repository."))
            .into_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_revision_says_only_what_is_known() {
        let mut revision = Revision {
            number: 7,
            ..Revision::default()
        };
        let date = |_| "today".to_owned();
        assert_eq!(summary(&revision), "Not visible to you");
        assert_eq!(about(&revision, date), "r7");
        revision.author = "Ana".to_owned();
        revision.date = "2026-12-24T23:32:25.798540Z".to_owned();
        assert_eq!(summary(&revision), "No message");
        assert_eq!(about(&revision, date), "r7  ·  Ana  ·  today");
        revision.message = "First\nsecond".to_owned();
        assert_eq!(summary(&revision), "First");
    }

    #[test]
    fn a_chosen_path_has_to_be_inside() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("wc");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        assert_eq!(inside(&folder, &folder.join("src")).as_deref(), Some("src"));
        assert_eq!(inside(&folder, &folder).as_deref(), Some("."));
        assert_eq!(inside(&folder, root.path()), None);
        assert!(is_under("src/a", "src") && is_under("a", "") && !is_under("srcs/a", "src"));
    }
}
