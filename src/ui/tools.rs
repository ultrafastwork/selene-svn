//! What is done now and then: cleaning up, locks, ignoring, and removing what isn't
//! versioned. The menus that start it, the dialogs, and the strip that says how it went.

use std::{path::PathBuf, rc::Rc, time::Duration};

use nsh_base::{ButtonElement, MenuElement, menu, menu_item, menu_separator};
use nsh_core::{
    EllipsizeMode,
    element::{ElementRef, Owner, Stored},
    prelude::*,
};

use super::{
    Client, State, action, caption,
    commit::{note, words},
    ignore, locks,
    log::Place,
    palette,
    prompts::asking,
    remove,
    resolve::kept_folder,
    revert::{compact, show},
};
use crate::svn::{
    Change, ChangeKind, Cleaned, CleanupError, CleanupProblem, Locked, SvnError, UpdateError,
    UpdateProblem, can_lock,
};

/// How often it is looked at whether everything was read again.
const TICK: Duration = Duration::from_millis(30);

/// Something to do later.
pub type Then = Rc<dyn Fn()>;

/// The dialog that shows.
#[derive(Clone)]
pub enum Sheet {
    /// Before a cleanup that nothing asked for.
    Cleanup,
    /// A cleanup was refused; what to do after one that works.
    Refused(CleanupError, Option<Then>),
    Remove,
    Ignore(Change),
    Ignored,
    /// Why a versioned item can't be ignored.
    Versioned(Change),
    Locks,
    Lock(Vec<String>),
    /// Taking locks over, or breaking them.
    Force(Rc<Vec<Locked>>, bool),
}

/// How the last thing went.
#[derive(Clone, Default)]
pub struct Message {
    pub title: String,
    pub bad: bool,
    pub advice: String,
    /// More of it, which can be long.
    pub detail: String,
    pub kept: Option<PathBuf>,
    pub buttons: Vec<(&'static str, Then)>,
}

/// A value that is only the same as itself.
pub struct Once<T: ?Sized>(pub Rc<T>);

impl<T: ?Sized> Clone for Once<T> {
    fn clone(&self) -> Once<T> {
        Once(self.0.clone())
    }
}

impl<T: ?Sized> PartialEq for Once<T> {
    fn eq(&self, other: &Once<T>) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// Every part is a handle, as in [`State`].
#[derive(Clone, Copy)]
pub struct Tools {
    sheet: Signal<Option<Once<Sheet>>>,
    message: Signal<Option<Once<Message>>>,
    /// What runs, in words.
    running: Signal<Option<&'static str>>,
    /// The user asked to close the window meanwhile.
    closing: Signal<bool>,
    /// The message for the next lock. It stays when locking fails.
    pub note: Signal<String>,
    /// The button that does no harm in the dialog that shows.
    pub first: ElementRef,
    /// The app's owner: what runs must outlive the panel that started it.
    owner: Stored<Owner>,
}

impl Tools {
    pub fn new() -> Tools {
        Tools {
            sheet: signal(None),
            message: signal(None),
            running: signal(None),
            closing: signal(false),
            note: signal(String::new()),
            first: element_ref(),
            owner: stored(Owner::current()),
        }
    }

    pub fn running(self) -> bool {
        self.running.with(Option::is_some)
    }

    pub fn folder_changed(self) {
        self.sheet.set(None);
        self.message.set(None);
    }

    /// The user asked to close the window. It waits for what runs.
    pub fn close_pressed(self) {
        if untracked(|| self.running()) {
            self.closing.set(true);
        }
    }

    pub fn open(self, sheet: Sheet) {
        self.sheet.set(Some(Once(Rc::new(sheet))));
    }

    pub fn close(self) {
        self.sheet.set(None);
    }

    pub fn say(self, message: Message) {
        self.message.set(Some(Once(Rc::new(message))));
    }

    /// Says why something didn't work, with a way on.
    pub fn failed(self, state: State, title: &str, error: UpdateError, again: Then) {
        let mut buttons: Vec<(&'static str, Then)> = Vec::new();
        match error.problem {
            UpdateProblem::WorkingCopyLocked => {
                let again = again.clone();
                buttons.push((
                    "Clean up and try again",
                    Rc::new(move || state.clean_up(Some(again.clone()))),
                ));
            }
            UpdateProblem::Forbidden => {
                let again = again.clone();
                buttons.push((
                    "Sign in as someone else",
                    Rc::new(move || {
                        let again = again.clone();
                        state.sign_in_as(move || again());
                    }),
                ));
            }
            _ => buttons.push(("Try again", again)),
        }
        self.say(Message {
            title: title.to_owned(),
            bad: true,
            advice: error.problem.explanation().to_owned(),
            detail: error.detail,
            buttons,
            ..Message::default()
        });
    }
}

impl State {
    /// Runs `work` to its end, whatever happens to the panel, and reads everything again.
    /// `finish` says whether there is nothing that the user has to read.
    pub fn work<T: Send + 'static, E: From<SvnError> + Send + 'static>(
        self,
        what: &'static str,
        work: impl FnOnce(Client, PathBuf) -> Result<T, E> + Send + 'static,
        finish: impl FnOnce(Result<T, E>) -> bool + 'static,
    ) {
        let tools = self.tools;
        let found = untracked(|| (self.client.get(), self.folder.get()));
        let (Some(client), Some(root)) = found else {
            return;
        };
        if untracked(|| self.busy()) {
            return;
        }
        batch(|| {
            tools.message.set(None);
            tools.running.set(Some(what));
        });
        let owner = tools.owner.with(|owner| *owner);
        owner.run(|| {
            spawn(async move {
                // Not `in_background`: that ends `svn` when its future is dropped.
                let result = blocking(move || work(client, root))
                    .await
                    .unwrap_or_else(|e| Err(SvnError::Io(e.to_string()).into()));
                let closing = tools.closing.get_untracked();
                let fine = batch(|| {
                    tools.closing.set(false);
                    tools.running.set(None);
                    self.snapshot.refetch();
                    self.ask_again();
                    finish(result)
                });
                if closing && fine && untracked(|| self.resolve.unfinished()) == 0 {
                    self.window.with(|window| window.close());
                }
            });
        });
    }

    /// Cleans up, and then goes on with `then`, which was interrupted.
    pub fn clean_up(self, then: Option<Then>) {
        self.clean_up_sure(false, then);
    }

    fn clean_up_sure(self, sure: bool, then: Option<Then>) {
        let tools = self.tools;
        let Some(kept) = kept_folder() else {
            tools.say(Message {
                title: "There is no folder for settings, so nothing was done.".to_owned(),
                bad: true,
                ..Message::default()
            });
            return;
        };
        self.work(
            "Cleaning up…",
            move |client, root| client.cleanup(&root, sure, &kept),
            move |result| match result {
                Ok(cleaned) => {
                    // What it changed has to be seen first.
                    let goes_on = cleaned.changed.is_empty();
                    tools.say(cleaned_up(cleaned));
                    if let Some(then) = then.filter(|_| goes_on) {
                        self.go_on(then);
                    }
                    goes_on
                }
                Err(error) => {
                    tools.open(Sheet::Refused(error, then));
                    false
                }
            },
        );
    }

    /// Does `then` when everything was read again, unless the user began something else
    /// or opened another folder.
    fn go_on(self, then: Then) {
        let folder = self.folder.get_untracked();
        let owner = self.tools.owner.with(|owner| *owner);
        owner.run(|| {
            spawn(async move {
                loop {
                    let _ = blocking(|| std::thread::sleep(TICK)).await;
                    if self.folder.get_untracked() != folder || untracked(|| self.busy()) {
                        return;
                    }
                    let reads = untracked(|| self.snapshot.loading() || self.loaded.is_loading());
                    if !reads {
                        break;
                    }
                }
                then();
            });
        });
    }
}

fn cleaned_up(cleaned: Cleaned) -> Message {
    let Cleaned { changed, kept } = cleaned;
    let title = "Cleaned up. The working copy is in order.".to_owned();
    if changed.is_empty() {
        return Message {
            title,
            ..Message::default()
        };
    }
    let count = match changed.len() {
        1 => "1 file".to_owned(),
        n => format!("{n} files"),
    };
    Message {
        title,
        advice: format!(
            "Finishing the interrupted work changed or removed {count}. The versions from before are kept for 30 days. Look at them before you go on."
        ),
        detail: changed.join("\n"),
        kept,
        ..Message::default()
    }
}

/// The button that cleans up after `then` failed, and tries it again.
pub fn clean_up_button(
    state: State,
    label: &'static str,
    then: impl Fn() + 'static,
) -> impl IntoElement {
    let then: Then = Rc::new(then);
    action(label, false, move || state.clean_up(Some(then.clone())))
        .disabled(move || state.busy())
        .test_id("clean-up-and-go-on")
}

/// Leads to who has locked what.
pub fn locks_button(state: State) -> impl IntoElement {
    action("Locks…", false, move || state.open_locks()).test_id("show-locks")
}

/// Says that the working copy is locked, before anything is tried.
pub fn banner(state: State) -> impl IntoElement {
    let is_locked = computed(move || {
        !state.busy()
            && state
                .snapshot
                .with(|s| s.is_some_and(|s| s.locked && state.is_current(s)))
    });
    when(
        move || is_locked.get(),
        move || {
            view()
                .test_id("locked-banner")
                .flex_row()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(palette::border())
                .bg(palette::panel())
                .child(
                    view()
                        .flex_1()
                        .child(
                            text("This working copy is locked")
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::deleted()),
                        )
                        .child(note(
                            || {
                                "An earlier operation was interrupted, or another Subversion program is at work. Until it is cleaned up, nothing can be committed or updated.".to_owned()
                            },
                            palette::muted(),
                        )),
                )
                .child(compact("Clean up", move || state.clean_up(None)).test_id("clean-up"))
        },
    )
}

/// Says what runs and how the last thing went.
pub fn outcome(state: State) -> impl IntoElement {
    let tools = state.tools;
    dynamic(move || {
        if let Some(what) = tools.running.get() {
            return strip()
                .child(
                    text(what)
                        .test_id("tool-running")
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::accent()),
                )
                .child(when(
                    move || tools.closing.get(),
                    || {
                        note(
                            || "Ultra SVN closes when this is done.".to_owned(),
                            palette::muted(),
                        )
                    },
                ))
                .into_element();
        }
        let Some(Once(message)) = tools.message.get() else {
            return view().into_element();
        };
        let Message {
            title,
            bad,
            advice,
            detail,
            kept,
            buttons,
        } = (*message).clone();
        let color = if bad {
            palette::deleted()
        } else {
            palette::added()
        };
        strip()
            .child(
                view()
                    .flex_1()
                    .child(
                        text(title)
                            .test_id("tool-message")
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .number_of_lines(2)
                            .text_overflow(EllipsizeMode::Middle),
                    )
                    .children(
                        (!advice.is_empty())
                            .then(|| note(move || advice.clone(), palette::muted())),
                    )
                    .children((!detail.is_empty()).then(|| words(detail))),
            )
            .children(kept.map(|kept| compact("Show it", move || show(kept.clone()))))
            .children(buttons.into_iter().map(|(label, then)| {
                compact(label, move || then())
                    .disabled(move || state.busy())
                    .test_id("tool-again")
                    .into_element()
            }))
            .child(
                nsh_base::button()
                    .on_press(move || tools.message.set(None))
                    .accessibility_label("Hide")
                    .test_id("hide-message")
                    .size(px(28.0))
                    .items_center()
                    .justify_center()
                    .rounded(px(6.0))
                    .hover(|s| s.bg(palette::hover()))
                    .child(text("✕").text_xs().text_color(palette::muted())),
            )
            .into_element()
    })
}

fn strip() -> View {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .px_4()
        .py_2()
        .border_b_1()
        .border_color(palette::border())
        .bg(palette::panel())
}

/// The dialog, over everything but a question of the server.
pub fn layer(state: State) -> impl IntoElement {
    let tools = state.tools;
    dynamic(move || {
        let Some(Once(sheet)) = tools.sheet.get() else {
            return view().into_element();
        };
        untracked(|| match (*sheet).clone() {
            Sheet::Cleanup => before_cleanup(state),
            Sheet::Refused(error, then) => refused(state, error, then),
            Sheet::Remove => remove::sheet(state),
            Sheet::Ignore(change) => ignore::sheet(state, change),
            Sheet::Ignored => ignore::ignored(state),
            Sheet::Versioned(change) => ignore::versioned(state, &change),
            Sheet::Locks => locks::sheet(state),
            Sheet::Lock(paths) => locks::lock(state, paths),
            Sheet::Force(shown, take) => locks::force(state, shown, take),
        })
    })
}

/// The button that has the focus in every dialog that can do harm, so Enter does none.
pub fn cancel(state: State, label: &'static str) -> ButtonElement {
    action(label, true, move || state.tools.close())
        .element_ref(&state.tools.first)
        .test_id("sheet-cancel")
}

fn before_cleanup(state: State) -> AnyElement {
    let tools = state.tools;
    let body = view()
        .child(caption(
            "This finishes what an interrupted Subversion operation left, and unlocks the working copy.",
        ))
        .child(caption(
            "Your changes stay, and unversioned files too. It is not done while another Subversion program is at work.",
        ));
    let buttons = view().child(cancel(state, "Cancel")).child(
        action("Clean up", false, move || {
            tools.close();
            state.clean_up(None);
        })
        .test_id("sheet-clean-up"),
    );
    asking(
        tools.first,
        move || tools.close(),
        "Clean up this working copy?",
        460.0,
        body,
        buttons,
    )
}

fn refused(state: State, error: CleanupError, then: Option<Then>) -> AnyElement {
    let tools = state.tools;
    let CleanupError { problem, detail } = error;
    let title = match problem {
        CleanupProblem::InUse => "Another Subversion program is at work",
        CleanupProblem::Unsure => "Is another program using this working copy?",
        _ => "Nothing was cleaned up",
    };
    let unsure = problem == CleanupProblem::Unsure;
    let label = if unsure {
        "Clean up anyway"
    } else {
        "Try again"
    };
    let body = view()
        .child(
            text(problem.explanation())
                .test_id("cleanup-problem")
                .text_sm(),
        )
        .children((!detail.is_empty()).then(|| words(detail)));
    let buttons = view().child(cancel(state, "Cancel")).child(
        action(label, false, move || {
            tools.close();
            state.clean_up_sure(unsure, then.clone());
        })
        .test_id("sheet-clean-up"),
    );
    let close = move || tools.close();
    asking(tools.first, close, title, 480.0, body, buttons)
}

fn popup(trigger: impl IntoElement) -> MenuElement {
    menu()
        .align(nsh_core::overlay::Align::End)
        .offset(px(4.0))
        .popup_class(
            "min-w-[220px] rounded-lg border border-[#e2e5ef] dark:border-[#262c3d] bg-[#ffffff] dark:bg-[#161a26] p-1 shadow-lg",
        )
        .trigger(trigger)
}

fn item(
    label: impl Into<SharedString>,
    id: &'static str,
    on_select: impl Fn() + 'static,
) -> impl IntoElement {
    menu_item()
        .on_select(on_select)
        .test_id(id)
        .px_2()
        .py(px(6.0))
        .rounded(px(5.0))
        .hover(|s| s.bg(palette::hover()))
        .focus(|s| s.bg(palette::hover()))
        .child(
            text(label.into())
                .text_sm()
                .text_color(palette::foreground()),
        )
}

fn trigger(label: &'static str, spoken: &'static str, id: &'static str) -> View {
    view()
        .test_id(id)
        .label(spoken)
        .px_3()
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(palette::border())
        .hover(|s| s.bg(palette::hover()))
        .child(text(label).text_xs().font_weight(FontWeight::MEDIUM))
}

/// What can be done with the whole working copy.
pub fn more(state: State) -> impl IntoElement {
    let tools = state.tools;
    let open = move |sheet: Sheet| {
        move || {
            if !untracked(|| state.busy()) {
                tools.open(sheet.clone());
            }
        }
    };
    popup(trigger("More", "More for this working copy", "more"))
        .child(item("Locks…", "menu-locks", open(Sheet::Locks)))
        .child(item("Ignored files…", "menu-ignored", open(Sheet::Ignored)))
        .child(menu_separator().h(px(1.0)).my_1().bg(palette::border()))
        .child(item("Clean up…", "menu-cleanup", open(Sheet::Cleanup)))
        .child(item(
            "Remove unversioned files…",
            "menu-remove",
            open(Sheet::Remove),
        ))
}

/// What else can be done with `change`, and its log if that has no button of its own.
pub fn more_of(state: State, change: Change, log: Option<Place>) -> AnyElement {
    let tools = state.tools;
    if change.kind == ChangeKind::Unversioned {
        return compact("Ignore…", move || {
            tools.open(Sheet::Ignore(change.clone()))
        })
        .disabled(move || state.busy())
        .test_id("ignore")
        .into_element();
    }
    if change.kind == ChangeKind::BesideConflict {
        return view().into_element();
    }
    let path = change.path.clone();
    let root = state.folder.get_untracked().unwrap_or_default();
    let mark = untracked(|| state.locks.with(|locks| locks.get(&path).cloned()));
    let mut menu = popup(trigger("⋯", "More for this file", "more-of-this"));
    if let Some(place) = log {
        menu = menu.child(item("Log of this file", "menu-log", move || {
            state.open_log_of(place.clone())
        }));
    }
    if can_lock(&change, &root) {
        menu = match mark {
            Some(locks::Mark::Mine | locks::Mark::Broken) => {
                menu.child(item("Unlock", "menu-unlock", move || {
                    state.unlock(vec![path.clone()])
                }))
            }
            Some(locks::Mark::Theirs(shown) | locks::Mark::Taken(shown)) => {
                let shown = Rc::new(vec![shown]);
                let (one, other) = (shown.clone(), shown);
                menu.child(item("Take over the lock…", "menu-take-over", move || {
                    tools.open(Sheet::Force(one.clone(), true));
                }))
                .child(item("Break the lock…", "menu-break", move || {
                    tools.open(Sheet::Force(other.clone(), false));
                }))
            }
            _ => menu.child(item("Lock…", "menu-lock", move || {
                tools.open(Sheet::Lock(vec![path.clone()]));
            })),
        };
    }
    menu.child(item(
        "Why can't I ignore this?",
        "menu-versioned",
        move || {
            tools.open(Sheet::Versioned(change.clone()));
        },
    ))
    .into_element()
}
