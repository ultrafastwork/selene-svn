//! The diff of the current change.

use nsh_base::{
    DiffHunk, DiffLayout, DiffLineRange, DiffSide, DiffStats, DiffView, DiffViewApi, diff_view,
};
use nsh_core::{EllipsizeMode, PointerEvents, element::ComponentRef, prelude::*};

use super::{
    State, Tab, caption, centered, in_background, incoming, palette, resolve, revert, segment,
    segments,
};
use crate::{
    lines,
    svn::{Change, ChangeKind, Diff, IncomingItem, Seen, SvnError, Swap},
};

/// What the diff is of.
#[derive(Clone)]
enum Subject {
    Local(Change),
    /// What the server did, and the revision it is from.
    Incoming(IncomingItem, u64),
}

impl Subject {
    fn of(state: State) -> Option<Subject> {
        match state.tab.get() {
            Tab::Changes => state.current().map(Subject::Local),
            Tab::Incoming => state
                .current_incoming()
                .map(|(item, revision)| Subject::Incoming(item, revision)),
        }
    }

    fn change(&self) -> &Change {
        match self {
            Subject::Local(change) => change,
            Subject::Incoming(item, _) => &item.change,
        }
    }

    /// The path, if it is in conflict here.
    fn conflict(&self) -> Option<&str> {
        match self {
            Subject::Local(change) if change.kind == ChangeKind::Conflicted => Some(&change.path),
            _ => None,
        }
    }
}

/// What fills the panel.
#[derive(Clone, PartialEq)]
enum Page {
    Nothing,
    Diff,
    /// The path of an item in conflict.
    Conflict(String),
}

/// A loaded diff, with its subject so the two always match.
#[derive(Clone)]
struct Loaded {
    subject: Subject,
    /// The file on disk just before it was read, if it is a local one.
    seen: Option<Seen>,
    content: Content,
}

/// What fills the place under the header.
#[derive(Clone, PartialEq)]
enum Body {
    /// The text of the change at a path, in a tab. The view stays when the text changes,
    /// and so does the place it is scrolled to.
    Text(Tab, String),
    Properties(SharedString),
    Notice(SharedString),
}

#[derive(Clone)]
enum Content {
    Text {
        old: SharedString,
        new: SharedString,
        stats: DiffStats,
    },
    Properties(SharedString),
    Notice(SharedString),
}

pub fn panel(state: State) -> impl IntoElement {
    let layout = signal(DiffLayout::Split);
    let loaded = resource(
        move || {
            let subject = Subject::of(state).filter(|s| s.conflict().is_none())?;
            Some((state.client.get()?, state.folder.get()?, subject))
        },
        |(client, folder, subject), _| async move {
            let (subject, seen, diff, stats) = in_background(move |cancel| {
                let seen = match &subject {
                    Subject::Local(change) => Some(Seen::of(&change.on_disk(&folder))),
                    Subject::Incoming(..) => None,
                };
                let diff = match &subject {
                    Subject::Local(change) => client.diff(&folder, change, cancel)?,
                    Subject::Incoming(item, revision) => {
                        client.incoming_diff(&folder, item, *revision, cancel)?
                    }
                };
                let stats = match &diff {
                    Diff::Text { old, new } => DiffView::stats(old.clone(), new.clone(), None),
                    _ => DiffStats::default(),
                };
                Ok::<_, SvnError>((subject, seen, diff, stats))
            })
            .await?;
            let content = match diff {
                Diff::Text { old, new } if old == new => {
                    Content::Notice("The text is unchanged".into())
                }
                Diff::Text { old, new } => Content::Text {
                    old: old.into(),
                    new: new.into(),
                    stats,
                },
                Diff::Properties(text) => Content::Properties(text.into()),
                Diff::Notice(text) => Content::Notice(text.into()),
            };
            Ok::<_, SvnError>(Loaded {
                subject,
                seen,
                content,
            })
        },
    );

    let page = computed(move || match Subject::of(state) {
        None => Page::Nothing,
        Some(subject) => match subject.conflict() {
            Some(path) => Page::Conflict(path.to_owned()),
            None => Page::Diff,
        },
    });
    let body = computed(move || {
        if let Some(error) = loaded.error() {
            return Body::Notice(error.to_string().into());
        }
        match loaded.get() {
            None => Body::Notice("Loading…".into()),
            Some(Loaded {
                subject, content, ..
            }) => match content {
                Content::Text { .. } => {
                    let tab = match &subject {
                        Subject::Local(_) => Tab::Changes,
                        Subject::Incoming(..) => Tab::Incoming,
                    };
                    Body::Text(tab, subject.change().path.clone())
                }
                Content::Properties(changes) => Body::Properties(changes),
                Content::Notice(notice) => Body::Notice(notice),
            },
        }
    });
    let diff = move || {
        view()
            .flex_1()
            .child(header(state, loaded, layout))
            .child(dynamic(move || match body.get() {
                Body::Text(tab, path) => untracked(|| texts(state, loaded, layout, tab, path)),
                Body::Properties(changes) => properties(changes),
                Body::Notice(notice) => message(notice),
            }))
    };
    let nothing = move || {
        dynamic(move || match state.tab.get() {
            Tab::Changes => centered()
                .child(
                    text("No local changes")
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(caption("This working copy is as it came from the server."))
                .into_element(),
            Tab::Incoming => incoming::nothing(state),
        })
    };
    view()
        .flex_1()
        .child(resolve::outcome(state))
        .child(revert::outcome(state))
        .child(dynamic(move || match page.get() {
            Page::Nothing => nothing().into_element(),
            Page::Diff => diff().into_element(),
            Page::Conflict(path) => resolve::panel(state, path).into_element(),
        }))
}

/// A change with its two texts.
#[derive(Clone, PartialEq)]
struct Texts {
    change: Change,
    old: SharedString,
    new: SharedString,
}

/// The diff of the text at `path`.
fn texts(
    state: State,
    loaded: Resource<Loaded, SvnError>,
    layout: Signal<DiffLayout>,
    tab: Tab,
    path: String,
) -> AnyElement {
    let name = path.rsplit('/').next().unwrap_or_default().to_owned();
    let last = stored(None::<Texts>);
    // When another change was loaded this view is about to go, and keeps its text.
    let texts = computed(move || {
        if let Some(Loaded {
            subject,
            content: Content::Text { old, new, .. },
            ..
        }) = loaded.get()
            && subject.change().path == path
            && matches!(subject, Subject::Local(_)) == (tab == Tab::Changes)
        {
            let change = subject.change().clone();
            last.replace(Some(Texts { change, old, new }));
        }
        last.with(|last| last.clone())
    });
    let selection = signal(None::<DiffLineRange>);
    let width = signal(px(0.0));
    let shown = component_ref::<DiffView>();
    let can = computed(move || {
        tab == Tab::Changes
            && texts.with(|t| t.as_ref().is_some_and(|t| revert::has_lines(&t.change)))
    });

    let block = move |hunk: &DiffHunk| {
        let Some(texts) = texts.get().filter(|_| can.get()) else {
            return view().into_element();
        };
        let both = (texts.old, texts.new);
        revert::in_text(state, &texts.change, both, vec![swap(hunk)], true).into_element()
    };
    let picked = move |range: &DiffLineRange| {
        // It is also asked about the line under the pointer.
        if !can.get() || selection.get() != Some(*range) {
            return view().into_element();
        }
        let Some(texts) = texts.get() else {
            return view().into_element();
        };
        lines_button(state, texts, range, shown, layout, width)
    };
    view()
        .flex_1()
        .on_layout(move |frame: &Bounds<Points>| width.set(frame.size.width))
        .child(
            diff_view()
                .old_value(move || texts.with(|t| t.as_ref().map(|t| t.old.clone())))
                .new_value(move || texts.with(|t| t.as_ref().map(|t| t.new.clone())))
                .language(name)
                .layout(layout)
                .classes(palette::diff())
                .render_hunk_actions(block)
                .render_add_annotation(picked)
                .on_line_selection_change(move |range: &Option<DiffLineRange>| {
                    selection.set(*range);
                })
                .component_ref(&shown)
                .flex_1(),
        )
        .into_element()
}

fn swap(hunk: &DiffHunk) -> Swap {
    let lines = |start: u32, count: u32| start as usize..(start + count) as usize;
    Swap {
        old: lines(hunk.old_start, hunk.old_lines),
        new: lines(hunk.new_start, hunk.new_lines),
    }
}

/// The button for the selected lines, at the right end of the last one.
fn lines_button(
    state: State,
    texts: Texts,
    range: &DiffLineRange,
    shown: ComponentRef<DiffView>,
    layout: Signal<DiffLayout>,
    width: Signal<Points>,
) -> AnyElement {
    let hunks = shown.api::<DiffViewApi>().map(|api| api.hunks());
    let hunks: Vec<Swap> = hunks.unwrap_or_default().iter().map(swap).collect();
    let is_old = range.side == DiffSide::Old;
    let both = (texts.old, texts.new);
    let swaps = lines::picked(
        &hunks,
        (&both.0, &both.1),
        is_old,
        range.start as usize..range.end as usize + 1,
    );
    if swaps.is_empty() {
        return view().into_element();
    }
    // The block's own button is at the end of its first line.
    let end = range.end as usize;
    let beside = hunks.iter().any(|hunk| {
        if is_old {
            hunk.old.start == end && !hunk.old.is_empty()
        } else {
            hunk.new.start == end && !hunk.new.is_empty()
        }
    });
    let wide = move || match layout.get() {
        DiffLayout::Split => width.get() * 0.5,
        _ => width.get(),
    };
    let gap = move || match (beside, is_old && layout.get() == DiffLayout::Split) {
        (true, false) => px(72.0),
        _ => px(12.0),
    };
    // From the left of the line numbers, where this is placed, to the end of the line.
    view()
        .absolute()
        .top_0()
        .left_0()
        .w(move || Length::from(wide()))
        .pr(gap)
        .flex_row()
        .justify_end()
        .pointer_events(PointerEvents::BoxNone)
        .child(revert::in_text(state, &texts.change, both, swaps, false))
        .into_element()
}

fn message(content: impl Into<SharedString>) -> AnyElement {
    centered().child(caption(content.into())).into_element()
}

fn properties(changes: SharedString) -> AnyElement {
    scroll()
        .flex_1()
        .child(
            text(changes)
                .p_4()
                .text_size(px(13.0))
                .line_height(px(20.0))
                .font_family("Consolas, monospace"),
        )
        .into_element()
}

fn header(
    state: State,
    loaded: Resource<Loaded, SvnError>,
    layout: Signal<DiffLayout>,
) -> impl IntoElement {
    let stats = computed(move || match loaded.get()?.content {
        Content::Text { stats, .. } if loaded.error().is_none() => Some(stats),
        _ => None,
    });
    let subject = move || match loaded.error() {
        // The last loaded diff is of another change.
        Some(_) => Subject::of(state),
        None => loaded.get().map(|l| l.subject),
    };
    let path = move || subject().map_or_else(String::new, |s| s.change().path.clone());
    let detail = move || {
        let Some(subject) = subject() else {
            return String::new();
        };
        let change = subject.change();
        let mut detail = change.kind.label().to_owned();
        if let Subject::Incoming(item, revision) = &subject {
            detail = format!("{detail} on the server, up to r{revision}");
            if let Some((note, _)) = state.meeting(item) {
                detail = format!("{detail}  ·  {note}");
            }
        }
        if change.copied {
            detail.push_str(", copied with history");
        }
        if change.properties && change.kind != ChangeKind::Properties {
            detail.push_str(", properties changed too");
        }
        detail
    };
    // All of the change that shows can go back, unless another one is being loaded.
    let whole = computed(move || {
        let Loaded { subject, seen, .. } = loaded.get()?;
        let Subject::Local(change) = subject else {
            return None;
        };
        (loaded.error().is_none()
            && change.kind.can_revert()
            && state.tab.get() == Tab::Changes
            && state.current().as_ref() == Some(&change))
        .then_some((change, seen?))
    });
    let added = move || format!("+{}", stats.get().unwrap_or_default().added);
    let deleted = move || format!("−{}", stats.get().unwrap_or_default().deleted);
    view()
        .h(px(56.0))
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .border_b_1()
        .border_color(palette::border())
        .child(
            view()
                .flex_1()
                .child(
                    text(path)
                        .test_id("diff-path")
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .number_of_lines(1)
                        .text_overflow(EllipsizeMode::Middle),
                )
                .child(caption(detail).text_xs()),
        )
        .child(when(
            move || stats.with(|s| s.is_some()),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(count(added, palette::added()))
                    .child(count(deleted, palette::deleted()))
            },
        ))
        .child(dynamic(move || match whole.get() {
            Some((change, seen)) => revert::whole(state, change, seen).into_element(),
            None => view().into_element(),
        }))
        .child(when(
            move || stats.with(|s| s.is_some()),
            move || {
                segments()
                    .child(layout_button("Split", DiffLayout::Split, layout))
                    .child(layout_button("Unified", DiffLayout::Unified, layout))
            },
        ))
}

fn count(content: impl Fn() -> String + 'static, color: AdaptiveColor) -> impl IntoElement {
    text(content)
        .text_xs()
        .tabular_nums()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
}

fn layout_button(
    label: &'static str,
    value: DiffLayout,
    layout: Signal<DiffLayout>,
) -> impl IntoElement {
    segment(
        label,
        move || layout.get() == value,
        move || layout.set(value),
    )
}
