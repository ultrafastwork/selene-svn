//! The diff of the current change.

use nsh_base::{DiffLayout, DiffStats, DiffView, diff_view};
use nsh_core::{EllipsizeMode, prelude::*};

use super::{
    State, Tab, caption, centered, in_background, incoming, palette, resolve, segment, segments,
};
use crate::svn::{Change, ChangeKind, Diff, IncomingItem, SvnError};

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
    content: Content,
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
            let (subject, diff, stats) = in_background(move |cancel| {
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
                Ok::<_, SvnError>((subject, diff, stats))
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
            Ok::<_, SvnError>(Loaded { subject, content })
        },
    );

    let page = computed(move || match Subject::of(state) {
        None => Page::Nothing,
        Some(subject) => match subject.conflict() {
            Some(path) => Page::Conflict(path.to_owned()),
            None => Page::Diff,
        },
    });
    let diff = move || {
        view()
            .flex_1()
            .child(header(state, loaded, layout))
            .child(dynamic(move || {
                if let Some(error) = loaded.error() {
                    return message(error.to_string());
                }
                let Some(Loaded { subject, content }) = loaded.get() else {
                    return message("Loading…");
                };
                match content {
                    Content::Text { old, new, .. } => diff_view()
                        .old_value(old)
                        .new_value(new)
                        .language(subject.change().file_name().to_owned())
                        .layout(layout)
                        .classes(palette::diff())
                        .flex_1()
                        .into_element(),
                    Content::Properties(changes) => properties(changes),
                    Content::Notice(notice) => message(notice),
                }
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
        .child(dynamic(move || match page.get() {
            Page::Nothing => nothing().into_element(),
            Page::Diff => diff().into_element(),
            Page::Conflict(path) => resolve::panel(state, path).into_element(),
        }))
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
                    .child(
                        segments()
                            .child(layout_button("Split", DiffLayout::Split, layout))
                            .child(layout_button("Unified", DiffLayout::Unified, layout)),
                    )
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
