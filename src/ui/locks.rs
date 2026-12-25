//! Locks: the marks in the list, the dialog with all of them, and locking, unlocking,
//! taking over and breaking.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
    rc::Rc,
};

use nsh_base::{checkbox, input};
use nsh_core::{EllipsizeMode, element::color, prelude::*};

use super::{
    State, action, caption,
    commit::{note, tick_box},
    palette,
    prompts::{asking, frame},
    revert::compact,
    tools::{Message, Sheet, Then, cancel},
};
use crate::{
    svn::{Holder, Lock, Locked, Outcome, Refusal, UpdateError},
    when::Moment,
};

/// How many paths are named before the rest is counted.
const NAMED: usize = 3;

/// What is known about the lock of a file.
#[derive(Debug, Clone, PartialEq)]
pub enum Mark {
    Mine,
    /// It is read-only until it is locked.
    Needed,
    Theirs(Locked),
    /// Someone took it over.
    Taken(Locked),
    Broken,
}

impl Mark {
    /// A few words, and whether they are a warning.
    pub fn words(&self) -> (String, bool) {
        match self {
            Mark::Mine => ("locked".to_owned(), false),
            Mark::Needed => ("needs lock".to_owned(), false),
            Mark::Theirs(locked) => (format!("{} has it", locked.lock.owner), true),
            Mark::Taken(locked) => (format!("{} took it", locked.lock.owner), true),
            Mark::Broken => ("lock broken".to_owned(), true),
        }
    }

    pub fn color(&self) -> AdaptiveColor {
        match self {
            Mark::Mine => palette::accent(),
            Mark::Needed => palette::muted(),
            _ => palette::deleted(),
        }
    }
}

/// A file with a lock, or that needs one.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    path: String,
    mark: Mark,
    lock: Option<Lock>,
}

/// What is known about locks, from here and from the server if it was asked, by path.
pub fn marks(
    held: &HashMap<String, Lock>,
    needed: &HashSet<String>,
    server: &[Locked],
) -> HashMap<String, Mark> {
    let mut marks: HashMap<String, Mark> = needed
        .iter()
        .map(|path| (path.clone(), Mark::Needed))
        .collect();
    marks.extend(held.keys().map(|path| (path.clone(), Mark::Mine)));
    for locked in server {
        let is_held = held.contains_key(&locked.path);
        let mark = match locked.holder {
            Holder::Other if !is_held => Mark::Theirs(locked.clone()),
            Holder::TookOver if is_held => Mark::Taken(locked.clone()),
            Holder::Broken if is_held => Mark::Broken,
            // What is here is newer than the answer.
            _ => continue,
        };
        marks.insert(locked.path.clone(), mark);
    }
    marks
}

/// Some of `paths` by name, and how many more there are.
pub fn named(paths: &[String]) -> String {
    let some = paths.iter().take(NAMED).cloned().collect::<Vec<_>>();
    match paths.len().saturating_sub(NAMED) {
        0 => some.join(", "),
        more => format!("{} and {more} more", some.join(", ")),
    }
}

fn files(count: usize) -> String {
    match count {
        1 => "1 file".to_owned(),
        n => format!("{n} files"),
    }
}

/// When a lock was made, and its message.
fn about(lock: &Lock) -> String {
    let date = match Moment::parse(&lock.created) {
        Some(moment) => format!("since {}", moment.long()),
        None => String::new(),
    };
    let comment = lock
        .comment
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let parts = [date, comment];
    let parts = parts.iter().filter(|part| !part.is_empty());
    parts.cloned().collect::<Vec<_>>().join("  ·  ")
}

fn refusal(path: &str, refusal: &Refusal) -> String {
    let why = match refusal {
        Refusal::Locked(lock) => {
            let about = about(lock);
            let about = if about.is_empty() {
                String::new()
            } else {
                format!(", {about}")
            };
            format!("{} has locked it{about}", lock.owner)
        }
        Refusal::Already => "you have locked it already".to_owned(),
        Refusal::OutOfDate => "there is a newer version on the server. Update first".to_owned(),
        Refusal::Forbidden => "you are not allowed to do this".to_owned(),
        Refusal::Folder => "only files can be locked".to_owned(),
        Refusal::NotCommitted => "it is not in the repository yet".to_owned(),
        Refusal::Name => "svn can't read this name with your Windows language settings".to_owned(),
        Refusal::Changed => {
            "its lock is no longer the one that was shown. Look at the new one first".to_owned()
        }
        Refusal::Other(words) => words.trim_end_matches('.').to_owned(),
    };
    format!("{path}: {why}.")
}

/// How `outcome` went, of what `did` is the word for, such as `Locked`.
fn told(state: State, did: &str, outcome: Outcome, again: Then) -> Message {
    let Outcome { done, refused } = outcome;
    let mut buttons: Vec<(&'static str, Then)> = Vec::new();
    let any = |of: fn(&Refusal) -> bool| refused.iter().any(|(_, why)| of(why));
    if any(|why| matches!(why, Refusal::Locked(_) | Refusal::Changed)) {
        buttons.push(("Locks…", Rc::new(move || state.open_locks())));
    }
    if any(|why| *why == Refusal::Forbidden) {
        buttons.push((
            "Sign in as someone else",
            Rc::new(move || {
                let again = again.clone();
                state.sign_in_as(move || again());
            }),
        ));
    }
    let lines = refused.iter().map(|(path, why)| refusal(path, why));
    let title = match (done.len(), refused.len()) {
        (0, _) => format!("{did} nothing"),
        (1, 0) => format!("{did} {}", done[0]),
        (n, 0) => format!("{did} {}", files(n)),
        (n, left) => format!("{did} {}, and {} not", files(n), files(left)),
    };
    Message {
        title,
        bad: !refused.is_empty(),
        detail: lines.collect::<Vec<_>>().join("\n"),
        buttons,
        ..Message::default()
    }
}

/// `file` as a path in the working copy at `root`, if it is in there.
fn inside(root: &Path, file: &Path) -> Option<String> {
    let real = |path: &Path| std::fs::canonicalize(path).ok();
    let inside = match file.strip_prefix(root) {
        Ok(inside) => inside.to_path_buf(),
        Err(_) => real(file)?.strip_prefix(real(root)?).ok()?.to_path_buf(),
    };
    Some(inside.to_string_lossy().replace('\\', "/")).filter(|path| !path.is_empty())
}

impl State {
    /// Shows all locks. The server is asked, as only it knows those of others.
    pub fn open_locks(self) {
        self.ask_server();
        self.tools.open(Sheet::Locks);
    }

    fn lock(self, paths: Vec<String>) {
        let tools = self.tools;
        let message = tools.note.get_untracked();
        let again: Then = {
            let paths = paths.clone();
            Rc::new(move || self.lock(paths.clone()))
        };
        self.work(
            "Locking…",
            move |client, root| client.lock(&root, &paths, &message),
            move |result| self.locked(result, "Locked", "Nothing was locked", again),
        );
    }

    pub fn unlock(self, paths: Vec<String>) {
        let again: Then = {
            let paths = paths.clone();
            Rc::new(move || self.unlock(paths.clone()))
        };
        self.work(
            "Unlocking…",
            move |client, root| client.unlock(&root, &paths),
            move |result| self.locked(result, "Unlocked", "Nothing was unlocked", again),
        );
    }

    fn force(self, shown: Rc<Vec<Locked>>, take: bool) {
        let message = self.tools.note.get_untracked();
        let locks = shown.to_vec();
        let again: Then = Rc::new(move || self.force(shown.clone(), take));
        let (doing, did, not) = match take {
            true => ("Taking over…", "Took over", "No lock was taken over"),
            false => ("Breaking…", "Broke the lock of", "No lock was broken"),
        };
        self.work(
            doing,
            move |client, root| match take {
                true => client.take_over(&root, &locks, &message),
                false => client.break_locks(&root, &locks),
            },
            move |result| self.locked(result, did, not, again),
        );
    }

    fn locked(
        self,
        result: Result<Outcome, UpdateError>,
        did: &str,
        not: &str,
        again: Then,
    ) -> bool {
        match result {
            Ok(outcome) => {
                let fine = outcome.refused.is_empty();
                if fine {
                    self.tools.note.set(String::new());
                }
                self.tools.say(told(self, did, outcome, again));
                fine
            }
            Err(error) => {
                self.tools.failed(self, not, error, again);
                false
            }
        }
    }

    fn choose_files(self) {
        let Some(root) = self.folder.get_untracked() else {
            return;
        };
        let dialog = file_dialog()
            .title("Choose the files to lock")
            .button_label("Choose")
            .directory(root.clone());
        spawn(async move {
            let files = match dialog.open_files().await {
                Ok(files) if files.is_empty() => return,
                Ok(files) => files,
                Err(error) => return ::log::warn!("no file dialog: {error}"),
            };
            let paths: Vec<String> = files.iter().filter_map(|f| inside(&root, f)).collect();
            if paths.len() < files.len() {
                self.tools.close();
                self.tools.say(Message {
                    title: "Nothing was locked".to_owned(),
                    bad: true,
                    advice: "Choose files that are in the opened working copy.".to_owned(),
                    ..Message::default()
                });
            } else {
                self.tools.open(Sheet::Lock(paths));
            }
        });
    }
}

/// All that is known about locks.
pub fn sheet(state: State) -> AnyElement {
    let tools = state.tools;
    let rows = computed(move || {
        let held = state.snapshot.get().map(|s| s.held).unwrap_or_default();
        state.locks.with(|marks| {
            let marks: BTreeMap<&String, &Mark> = marks.iter().collect();
            let rows = marks.into_iter().map(|(path, mark)| Row {
                path: path.clone(),
                mark: mark.clone(),
                lock: match mark {
                    Mark::Theirs(locked) | Mark::Taken(locked) => Some(locked.lock.clone()),
                    Mark::Mine | Mark::Broken => held.get(path).cloned(),
                    Mark::Needed => None,
                },
            });
            let mut rows: Vec<Row> = rows.collect();
            // Those that only need one can be many.
            rows.sort_by_key(|row| row.mark == Mark::Needed);
            Rc::new(rows)
        })
    });
    let ticked = signal(HashSet::<String>::new());
    // The ticked files of each kind.
    let picked = move |of: fn(&Mark) -> bool| {
        computed(move || {
            ticked.with(|ticked| {
                rows.with(|rows| {
                    let rows = rows.iter();
                    rows.filter(|row| of(&row.mark) && ticked.contains(&row.path))
                        .cloned()
                        .collect::<Vec<_>>()
                })
            })
        })
    };
    let ours = picked(|mark| matches!(mark, Mark::Mine | Mark::Broken | Mark::Taken(_)));
    let free = picked(|mark| *mark == Mark::Needed);
    let others = picked(|mark| matches!(mark, Mark::Theirs(_) | Mark::Taken(_)));
    let paths = |rows: Memo<Vec<Row>>| {
        let rows = rows.get_untracked().into_iter();
        rows.map(|row| row.path).collect::<Vec<_>>()
    };
    let shown = move || {
        let rows = others.get_untracked().into_iter();
        let locks = rows.filter_map(|row| match row.mark {
            Mark::Theirs(locked) | Mark::Taken(locked) => Some(locked),
            _ => None,
        });
        Rc::new(locks.collect::<Vec<_>>())
    };

    let row = move |at: usize| {
        let Some(row) = rows.with(|rows| rows.get(at).cloned()) else {
            return view().into_element();
        };
        let who = match &row.mark {
            Mark::Mine => "You have locked it".to_owned(),
            Mark::Needed => "Read-only until you lock it".to_owned(),
            Mark::Theirs(locked) => format!("{} has locked it", locked.lock.owner),
            Mark::Taken(locked) => format!("{} took over your lock", locked.lock.owner),
            Mark::Broken => "Your lock was broken: nobody has it now".to_owned(),
        };
        let more = row.lock.as_ref().map(about).unwrap_or_default();
        let detail = match more.is_empty() {
            true => who,
            false => format!("{who}  ·  {more}"),
        };
        let path = row.path.clone();
        let on = {
            let path = path.clone();
            computed(move || ticked.with(|ticked| ticked.contains(&path)))
        };
        let color = match row.mark {
            Mark::Needed => palette::muted(),
            _ => row.mark.color(),
        };
        checkbox()
            .checked(on)
            .on_change({
                let path = path.clone();
                move |on: &bool| {
                    ticked.update(|ticked| {
                        if *on {
                            ticked.insert(path.clone());
                        } else {
                            ticked.remove(&path);
                        }
                    });
                }
            })
            .accessibility_label(format!("{path}, {detail}"))
            .h(px(48.0))
            .px_2()
            .rounded(px(6.0))
            .hover(|s| s.bg(palette::hover()))
            .justify_center()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(tick_box(move || on.get(), || false))
                    .child(
                        view()
                            .flex_1()
                            .child(
                                text(path)
                                    .text_sm()
                                    .number_of_lines(1)
                                    .text_overflow(EllipsizeMode::Middle),
                            )
                            .child(text(detail).text_xs().text_color(color).number_of_lines(1)),
                    ),
            )
            .into_element()
    };
    let asks = move || state.loaded.is_loading();
    let known = move || state.incoming().is_some();
    let server = move || match (asks(), known()) {
        (true, _) => "Asking the server who has locked what…".to_owned(),
        (_, true) => "With the locks of others, as the server gave them.".to_owned(),
        _ => match state.loaded.problem() {
            Some(error) => error.problem.explanation().to_owned(),
            None => "The locks of others show after the server was asked.".to_owned(),
        },
    };
    let body = view()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    note(server, palette::muted())
                        .test_id("locks-note")
                        .flex_1(),
                )
                .child(
                    compact("Ask the server", move || state.ask_server())
                        .disabled(asks)
                        .test_id("ask-locks"),
                )
                .child(
                    compact("Lock files…", move || state.choose_files())
                        .disabled(move || state.busy())
                        .test_id("choose-files"),
                ),
        )
        .child(dynamic(move || {
            if rows.with(|rows| rows.is_empty()) {
                return caption(move || {
                    if state.needed.loading() {
                        "Looking for files that need a lock…"
                    } else {
                        "No file is locked, and none needs a lock."
                    }
                })
                .test_id("no-locks")
                .into_element();
            }
            list(
                move || rows.with(|rows| rows.len()),
                move |at| dynamic(move || row(at.index())),
            )
            .estimated_item_size(px(48.0))
            .test_id("locks-list")
            .h(px(260.0))
            .into_element()
        }));
    // At the bottom, where they stay in sight in a low window too.
    let actions = view()
        .flex_1()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            compact("Lock…", move || tools.open(Sheet::Lock(paths(free))))
                .disabled(move || free.with(Vec::is_empty) || state.busy())
                .test_id("lock-ticked"),
        )
        .child(
            compact("Unlock", move || {
                let paths = paths(ours);
                tools.close();
                state.unlock(paths);
            })
            .disabled(move || ours.with(Vec::is_empty) || state.busy())
            .test_id("unlock-ticked"),
        )
        .child(
            compact("Take over…", move || {
                tools.open(Sheet::Force(shown(), true));
            })
            .disabled(move || others.with(Vec::is_empty) || state.busy())
            .test_id("take-ticked"),
        )
        .child(
            compact("Break…", move || tools.open(Sheet::Force(shown(), false)))
                .disabled(move || others.with(Vec::is_empty) || state.busy())
                .test_id("break-ticked"),
        );
    let buttons = view()
        .items_center()
        .child(actions)
        .child(cancel(state, "Close"));
    asking(
        tools.first,
        move || tools.close(),
        "Locks",
        640.0,
        body,
        buttons,
    )
}

fn message_box(state: State, focused: bool) -> impl IntoElement {
    let words = state.tools.note;
    input()
        .value(words)
        .on_change(move |text: &str| words.set(text.to_owned()))
        .multiline(true)
        .auto_correct(false)
        .auto_focus(focused)
        .placeholder("Message, if you like: why you need it")
        .label("Lock message")
        .test_id("lock-message")
        .text_sm()
        .text_color(palette::foreground())
        .placeholder_color(move || color(palette::muted()))
        .px_3()
        .py_2()
        .min_h(px(64.0))
        .max_h(px(120.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(palette::control())
        .focus(|s| s.border_color(palette::accent()))
        .bg(palette::background())
}

/// Locks `paths`, with a message.
pub fn lock(state: State, paths: Vec<String>) -> AnyElement {
    let tools = state.tools;
    let body = view()
        .child(text(named(&paths)).test_id("lock-paths").text_sm())
        .child(caption(
            "Until you unlock them or commit them, nobody else can commit these files. Everyone can see the message.",
        ))
        .child(message_box(state, true));
    let title = format!("Lock {}?", files(paths.len()));
    let buttons = view()
        .child(action("Cancel", false, move || tools.close()).test_id("sheet-cancel"))
        .child(
            action("Lock", true, move || {
                tools.close();
                state.lock(paths.clone());
            })
            .test_id("sheet-lock"),
        );
    frame(move || tools.close(), title, 460.0, body, buttons)
}

/// Asks before the locks of others are taken over or broken.
pub fn force(state: State, shown: Rc<Vec<Locked>>, take: bool) -> AnyElement {
    let tools = state.tools;
    let owners: BTreeSet<&str> = shown.iter().map(|l| l.lock.owner.as_str()).collect();
    let who = owners.into_iter().collect::<Vec<_>>().join(" and ");
    let title = match (take, shown.len()) {
        (true, 1) => format!("Take over the lock of {who}?"),
        (true, n) => format!("Take over {n} locks of {who}?"),
        (false, 1) => format!("Break the lock of {who}?"),
        (false, n) => format!("Break {n} locks of {who}?"),
    };
    let what = match take {
        true => format!(
            "You will have the lock, and {who} can't commit the file any more. Subversion doesn't tell {who}. If they are working on it, their work will conflict with yours. Ask them first if you can."
        ),
        false => format!(
            "Nobody will have the lock, so everyone can commit the file. Subversion doesn't tell {who}. If they are working on it, their work can end in a conflict. Ask them first if you can."
        ),
    };
    let rows = shown.iter().take(6).map(|locked| {
        let about = about(&locked.lock);
        view()
            .child(text(locked.path.clone()).text_sm().number_of_lines(1))
            .child(
                caption(format!("{}  ·  {about}", locked.lock.owner))
                    .text_xs()
                    .number_of_lines(2),
            )
            .into_element()
    });
    let more = shown.len().saturating_sub(6);
    let body = view()
        .child(
            view()
                .gap_2()
                .p_3()
                .rounded(px(8.0))
                .bg(palette::panel())
                .children(rows)
                .children((more > 0).then(|| caption(format!("and {more} more")).text_xs())),
        )
        .child(text(what).test_id("force-note").text_sm())
        .children(take.then(|| message_box(state, false).into_element()));
    let label = if take { "Take over" } else { "Break the lock" };
    let buttons = view().child(cancel(state, "Cancel")).child(
        action(label, false, move || {
            tools.close();
            state.force(shown.clone(), take);
        })
        .test_id("sheet-force"),
    );
    asking(
        tools.first,
        move || tools.close(),
        title,
        480.0,
        body,
        buttons,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locked(path: &str, holder: Holder) -> Locked {
        let mut lock = Lock::default();
        "ben".clone_into(&mut lock.owner);
        "My\nwork".clone_into(&mut lock.comment);
        Locked {
            path: path.to_owned(),
            holder,
            lock,
        }
    }

    #[test]
    fn what_is_here_counts_more_than_an_old_answer() {
        let held = HashMap::from([
            ("mine".to_owned(), Lock::default()),
            ("taken".to_owned(), Lock::default()),
        ]);
        let needed = HashSet::from(["mine".to_owned(), "free".to_owned()]);
        let server = [
            locked("mine", Holder::Other),
            locked("taken", Holder::TookOver),
            locked("gone", Holder::Me),
            locked("theirs", Holder::Other),
        ];
        let marks = marks(&held, &needed, &server);
        assert_eq!(marks["mine"], Mark::Mine);
        assert_eq!(marks["free"], Mark::Needed);
        assert_eq!(marks["taken"].words(), ("ben took it".to_owned(), true));
        assert_eq!(marks["theirs"].words(), ("ben has it".to_owned(), true));
        assert_eq!(marks.len(), 4);
    }

    #[test]
    fn refusals_are_sentences() {
        let lock = locked("a", Holder::Other).lock;
        assert_eq!(
            refusal("a", &Refusal::Locked(lock)),
            "a: ben has locked it, My work."
        );
        assert_eq!(refusal("a", &Refusal::Other("No.".into())), "a: No.");
        let paths = ["a", "b", "c", "d", "e"].map(str::to_owned);
        assert_eq!(named(&paths), "a, b, c and 2 more");
        assert_eq!(named(&paths[..2]), "a, b");
    }
}
