//! The screen: the lists of changes, of what is incoming and of the log, and the diff.

mod changes;
mod commit;
mod diff;
mod ignore;
mod incoming;
mod locks;
mod log;
mod palette;
mod prompts;
mod remove;
mod resolve;
mod revert;
mod tools;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use nsh_base::{ButtonElement, button, h_resizable, resizable_panel, title_bar};
use nsh_core::{
    desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes},
    element::{
        Stored,
        desktop::{WindowRef, current_window, window as app_window},
    },
    prelude::*,
};

use crate::{
    recent,
    svn::{Cancel, CancelOnDrop, Change, Lock, Stamp, SvnBackend, SvnCli, SvnError, WorkingCopy},
};

use commit::Commit;
use incoming::Update;
use locks::Mark;
use log::Log;
use prompts::Prompts;
use resolve::Resolve;
use revert::Reverts;
use tools::Tools;

type Client = Arc<dyn SvnBackend>;

/// What the last read of a working copy found.
#[derive(Clone)]
struct Snapshot {
    working_copy: Rc<WorkingCopy>,
    changes: Rc<Vec<Change>>,
    /// An operation was interrupted, or is at work.
    locked: bool,
    /// The locks of this working copy, by path.
    held: Rc<HashMap<String, Lock>>,
    /// The state of what Subversion knows, from just before.
    stamp: Option<Stamp>,
}

/// What the list at the left holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Changes,
    Incoming,
    Log,
}

/// The screen's state. Every part is a handle, so it is copied into closures.
#[derive(Clone, Copy)]
struct State {
    client: Resource<Client, SvnError>,
    folder: Signal<Option<PathBuf>>,
    /// The folder the user chose, until it has opened and is remembered.
    chosen: Stored<Option<PathBuf>>,
    snapshot: Resource<Snapshot, SvnError>,
    /// The path the user picked; the first change shows until then.
    picked: Signal<Option<String>>,
    filter: Signal<String>,
    commit: Commit,
    tab: Signal<Tab>,
    update: Update,
    loaded: incoming::Loaded,
    log: Log,
    log_loaded: log::Loaded,
    resolve: Resolve,
    reverts: Reverts,
    tools: Tools,
    /// The files that are read-only until they are locked.
    needed: Resource<Rc<HashSet<String>>, SvnError>,
    /// What is known about locks, by path.
    locks: Memo<Rc<HashMap<String, Mark>>>,
    prompts: Prompts,
    window: Stored<WindowRef>,
}

impl State {
    #[expect(clippy::too_many_arguments, reason = "each is a part of the state")]
    fn new(
        commit: Commit,
        update: Update,
        log: Log,
        resolve: Resolve,
        reverts: Reverts,
        tools: Tools,
        window: WindowRef,
        settings: Option<PathBuf>,
    ) -> State {
        let prompts = Prompts::new();
        let client = resource(
            || Some(()),
            move |(), _| {
                let (settings, ask) = (settings.clone(), prompts.asker());
                in_background(move |_| {
                    let client = SvnCli::discover()?.with(settings, Some(ask));
                    Ok(Arc::new(client) as Client)
                })
            },
        );
        let folder = signal(recent::first_folder());
        let chosen = stored(None);
        let snapshot = resource(
            move || Some((client.get()?, folder.get()?)),
            move |(client, folder), _| async move {
                let root = folder.clone();
                let (stamp, working_copy, status) = in_background(move |cancel| {
                    let stamp = Stamp::of(&root);
                    let working_copy = client.info(&root, cancel)?;
                    Ok((stamp, working_copy, client.look(&root, cancel)?))
                })
                .await?;
                if chosen
                    .with(|chosen| chosen.take_if(|f| *f == folder))
                    .is_some()
                {
                    recent::remember(&folder);
                }
                Ok(Snapshot {
                    working_copy: Rc::new(working_copy),
                    changes: Rc::new(status.changes),
                    locked: status.locked,
                    held: Rc::new(
                        status
                            .held
                            .into_iter()
                            .map(|held| (held.path, held.lock))
                            .collect(),
                    ),
                    stamp,
                })
            },
        );
        let tab = signal(Tab::Changes);
        let loaded = update.load(client, folder);
        // An edit of a file doesn't change what needs a lock, so it isn't read again.
        let known = computed(move || {
            snapshot.with(|s| {
                let s = s?;
                Some((s.working_copy.path.clone(), s.stamp.clone()))
            })
        });
        let needed = resource(
            move || Some((client.get()?, known.get()?.0)),
            |(client, root), _| async move {
                let found = in_background(move |cancel| client.needing_lock(&root, cancel)).await?;
                Ok(Rc::new(found.into_iter().collect::<HashSet<_>>()))
            },
        );
        let locks = computed(move || {
            let held = snapshot.get().map(|s| s.held).unwrap_or_default();
            let needed = needed.get().unwrap_or_default();
            let server = loaded.answer_for(folder);
            let server = server.as_ref().map_or(&[][..], |answer| &answer.locks);
            Rc::new(locks::marks(&held, &needed, server))
        });
        State {
            client,
            folder,
            chosen,
            snapshot,
            picked: signal(None),
            filter: signal(String::new()),
            commit,
            tab,
            update,
            loaded,
            log,
            log_loaded: log::load(log, client, tab),
            resolve,
            reverts,
            tools,
            needed,
            locks,
            prompts,
            window: stored(window),
        }
    }

    /// Whether the snapshot is of the folder that is open. It is still the last one's
    /// while another folder loads, and when that one can't be read.
    fn is_current(self, snapshot: &Snapshot) -> bool {
        self.folder
            .with(|f| f.as_ref() == Some(&snapshot.working_copy.path))
    }

    /// Whether something runs that changes the working copy.
    fn busy(self) -> bool {
        self.commit.running()
            || self.update.running()
            || self.resolve.running()
            || self.reverts.running()
            || self.tools.running()
    }

    /// The change whose diff shows.
    fn current(self) -> Option<Change> {
        let changes = self.snapshot.get()?.changes;
        let picked = self.picked.get();
        let found = picked.and_then(|path| changes.iter().find(|c| c.path == path));
        found.or(changes.first()).cloned()
    }

    fn refresh(self) {
        if let Some(snapshot) = self.snapshot.get() {
            self.commit.keep_only(&snapshot.changes);
        }
        if self.client.error().is_some() {
            self.client.refetch();
        } else {
            self.snapshot.refetch();
            self.ask_again();
            self.refresh_log();
        }
    }

    fn open(self) {
        spawn(async move {
            if !self
                .resolve
                .may_leave("Open another folder?", "Go on")
                .await
            {
                return;
            }
            match file_dialog().button_label("Open").open_folder().await {
                Ok(Some(folder)) => {
                    self.chosen.replace(Some(folder.clone()));
                    batch(|| {
                        self.picked.set(None);
                        self.filter.set(String::new());
                        self.commit.folder_changed();
                        self.tab.set(Tab::Changes);
                        self.update.folder_changed();
                        self.log.folder_changed();
                        self.resolve.folder_changed();
                        self.reverts.folder_changed();
                        self.tools.folder_changed();
                        self.folder.set(Some(folder));
                    });
                }
                Ok(None) => {}
                Err(error) => ::log::warn!("no folder dialog: {error}"),
            }
        });
    }
}

/// Runs `work` off the UI thread. Dropping the future ends the `svn` process.
async fn in_background<T: Send + 'static, E: From<SvnError> + Send + 'static>(
    work: impl FnOnce(&Cancel) -> Result<T, E> + Send + 'static,
) -> Result<T, E> {
    let cancel = Cancel::default();
    let _guard = CancelOnDrop(cancel.clone());
    blocking(move || work(&cancel))
        .await
        .unwrap_or_else(|e| Err(SvnError::Io(e.to_string()).into()))
}

/// What fills the window under the title bar.
#[derive(Clone, PartialEq)]
enum Page {
    Welcome,
    Loading,
    Problem(String),
    Changes,
}

/// The props of [`App`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct AppProps {
    /// The folder with Subversion's settings, if it is not the user's.
    #[prop(default)]
    pub settings: Prop<Option<SharedString>>,
}

/// The application's root component.
#[component]
pub fn App(props: AppProps) -> impl IntoElement {
    let mut bar = TitleBarOptions::default();
    bar.style = TitleBarStyle::Hidden;
    bar.height = Some(px(48.0));
    let mut attributes = WindowAttributes::default();
    attributes.title_bar = Some(bar);
    attributes.min_size = Some(Some(size(px(720.0), px(420.0))));
    let commit = Commit::new();
    let update = Update::new();
    let log = Log::new();
    let resolve = Resolve::new();
    let reverts = Reverts::new();
    let tools = Tools::new();
    app_window()
        .id("main")
        .title("Ultra SVN".to_owned())
        .attributes(attributes)
        // What changes the working copy has to end before the window goes, or nobody
        // sees how it went. Choices that would be lost are asked about.
        .attributes(move || {
            let mut attributes = WindowAttributes::default();
            attributes.close_on_press = Some(
                !commit.running()
                    && !update.running()
                    && !resolve.running()
                    && !reverts.running()
                    && !tools.running()
                    && resolve.unfinished() == 0,
            );
            attributes
        })
        .content(move || {
            let window = current_window();
            let settings = props.settings.get_untracked();
            let settings = settings.map(|folder| PathBuf::from(folder.as_str()));
            let state = State::new(
                commit, update, log, resolve, reverts, tools, window, settings,
            );
            state.window.with(|window| {
                window.on_close_press(move |_| {
                    commit.close_pressed();
                    update.close_pressed();
                    resolve.close_pressed(state);
                    reverts.close_pressed();
                    tools.close_pressed();
                });
            });
            let page = computed(move || {
                if let Some(error) = state.client.error() {
                    Page::Problem(error.to_string())
                } else if state.folder.with(Option::is_none) {
                    Page::Welcome
                } else if let Some(error) = state.snapshot.error() {
                    Page::Problem(error.to_string())
                } else if state.snapshot.with(|s| s.is_some()) {
                    Page::Changes
                } else {
                    Page::Loading
                }
            });
            view()
                .flex_1()
                .bg(palette::background())
                .text_color(palette::foreground())
                .child(header(state))
                .child(dynamic(move || match page.get() {
                    Page::Welcome => welcome(state).into_element(),
                    Page::Loading => centered()
                        .child(caption("Reading the working copy…"))
                        .into_element(),
                    Page::Problem(message) => problem(state, message).into_element(),
                    Page::Changes => workspace(state).into_element(),
                }))
                .child(tools::layer(state))
                .child(prompts::layer(state))
        })
}

fn header(state: State) -> impl IntoElement {
    let working_copy = computed(move || {
        let snapshot = state.snapshot.get().filter(|s| state.is_current(s))?;
        state
            .snapshot
            .error()
            .is_none()
            .then_some(snapshot.working_copy)
    });
    let name = move || {
        let folder = state.folder.get();
        let name = folder.as_deref().and_then(|f| f.file_name());
        name.map_or_else(
            || "Ultra SVN".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        )
    };
    let place = move || {
        working_copy.get().map_or_else(String::new, |w| {
            format!("{}  ·  r{}", w.relative_url, w.revision)
        })
    };
    title_bar()
        .h(px(48.0))
        .bg(palette::panel())
        .border_b_1()
        .border_color(palette::border())
        .child(
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .gap_3()
                .px_4()
                .child(
                    text(name)
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .number_of_lines(1),
                )
                .child(
                    text(place)
                        .flex_1()
                        .text_xs()
                        .text_color(palette::muted())
                        .number_of_lines(1),
                )
                .child(when(
                    move || state.folder.with(Option::is_some),
                    move || {
                        quiet_button(
                            move || {
                                if state.snapshot.loading() {
                                    "Refreshing…"
                                } else {
                                    "Refresh"
                                }
                            },
                            state,
                            move || state.refresh(),
                        )
                    },
                ))
                .child(when(
                    move || state.folder.with(Option::is_some),
                    move || tools::more(state),
                ))
                .child(quiet_button(|| "Open…", state, move || state.open())),
        )
}

fn workspace(state: State) -> impl IntoElement {
    view()
        .flex_1()
        .child(tools::banner(state))
        .child(tools::outcome(state))
        .child(columns(state))
}

fn columns(state: State) -> impl IntoElement {
    h_resizable()
        .flex_1()
        .handle_style(|s| s.bg(palette::border()))
        .handle_accessibility_label("Resize the list of changes")
        .child(
            resizable_panel()
                .size(px(320.0))
                .size_range(px(260.0)..px(560.0))
                .bg(palette::panel())
                .child(tabs(state))
                .child(dynamic(move || match state.tab.get() {
                    Tab::Changes => changes::panel(state).into_element(),
                    Tab::Incoming => incoming::panel(state).into_element(),
                    Tab::Log => log::panel(state).into_element(),
                })),
        )
        .child(resizable_panel().child(diff::panel(state)))
}

fn tabs(state: State) -> impl IntoElement {
    let changes = move || {
        let count = state.snapshot.with(|s| s.map_or(0, |s| s.changes.len()));
        format!("Changes {count}")
    };
    let incoming = move || match state.incoming() {
        Some(incoming) => format!("Incoming {}", incoming.items.len()),
        None => "Incoming".to_owned(),
    };
    let is = move |tab| move || state.tab.get() == tab;
    segments()
        .h(px(32.0))
        .mt_3()
        .mx_3()
        .child(
            segment(changes, is(Tab::Changes), move || {
                state.tab.set(Tab::Changes);
            })
            .flex_1()
            .test_id("tab-changes"),
        )
        .child(
            segment(incoming, is(Tab::Incoming), move || state.open_incoming())
                .flex_1()
                .test_id("tab-incoming"),
        )
        .child(segment("Log", is(Tab::Log), move || state.open_log()).test_id("tab-log"))
}

/// The frame around [`segment`]s, of which one is chosen.
fn segments() -> View {
    view()
        .flex_row()
        .p(px(2.0))
        .rounded(px(7.0))
        .bg(palette::panel())
        .border_1()
        .border_color(palette::border())
}

fn segment(
    label: impl IntoReactive<SharedString>,
    selected: impl Fn() -> bool + 'static,
    on_press: impl Fn() + 'static,
) -> ButtonElement {
    button()
        .on_press(on_press)
        .selected(selected)
        .items_center()
        .justify_center()
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(5.0))
        .hover(|s| s.bg(palette::hover()))
        .selected_style(|s| s.bg(palette::selected()))
        .child(text(label).text_xs().font_weight(FontWeight::MEDIUM))
}

/// A button for a panel. Only the main one is filled.
fn action(
    label: impl IntoReactive<SharedString>,
    main: bool,
    on_press: impl Fn() + 'static,
) -> ButtonElement {
    let (fill, color, focused) = if main {
        (
            palette::accent(),
            palette::on_accent(),
            palette::foreground(),
        )
    } else {
        (
            palette::background(),
            palette::foreground(),
            palette::accent(),
        )
    };
    button()
        .on_press(on_press)
        .items_center()
        .justify_center()
        .px_4()
        .py_2()
        .rounded(px(8.0))
        .border_1()
        .border_color(if main { fill } else { palette::border() })
        .bg(fill)
        .focus_visible(move |s| s.border_color(focused))
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.75))
        .disabled_style(|s| s.opacity(0.45))
        .child(
            text(label)
                .text_sm()
                .number_of_lines(1)
                .font_weight(FontWeight::MEDIUM)
                .text_color(color),
        )
}

fn welcome(state: State) -> impl IntoElement {
    centered()
        .child(
            text("Open a working copy")
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(caption("Choose a folder you checked out with Subversion."))
        .child(main_button("Open folder", move || state.open()))
}

fn problem(state: State, message: String) -> impl IntoElement {
    centered()
        .child(
            text("Ultra SVN can't show this")
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(caption(message).text_center().max_w(px(520.0)))
        .child(main_button("Try again", move || state.refresh()))
}

fn centered() -> View {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
}

fn caption(content: impl IntoReactive<SharedString>) -> Text {
    text(content).text_sm().text_color(palette::muted())
}

fn main_button(label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .on_press(on_press)
        .mt_2()
        .px_4()
        .py_2()
        .rounded(px(8.0))
        .bg(palette::accent())
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.75))
        .child(
            text(label)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::on_accent()),
        )
}

fn quiet_button(
    label: impl Fn() -> &'static str + 'static,
    state: State,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .on_press(on_press)
        // The list must stay what is being committed or updated.
        .disabled(move || state.busy())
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
