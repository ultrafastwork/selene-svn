//! The diff of the current change.

use nsh_base::{DiffLayout, DiffStats, DiffView, button, diff_view};
use nsh_core::{EllipsizeMode, prelude::*};

use super::{State, caption, centered, in_background, palette};
use crate::svn::{Change, ChangeKind, Diff, SvnError};

/// A loaded diff, with the change it belongs to so the two always match.
#[derive(Clone)]
struct Loaded {
    change: Change,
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
        move || Some((state.client.get()?, state.folder.get()?, state.current()?)),
        |(client, folder, change), _| async move {
            let (change, diff, stats) = in_background(move |cancel| {
                let diff = client.diff(&folder, &change, cancel)?;
                let stats = match &diff {
                    Diff::Text { old, new } => DiffView::stats(old.clone(), new.clone(), None),
                    _ => DiffStats::default(),
                };
                Ok((change, diff, stats))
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
            Ok::<_, SvnError>(Loaded { change, content })
        },
    );

    let any = computed(move || state.snapshot.get().is_some_and(|s| !s.changes.is_empty()));
    when(any, move || {
        view()
            .flex_1()
            .child(header(state, loaded, layout))
            .child(dynamic(move || {
                if let Some(error) = loaded.error() {
                    return message(error.to_string());
                }
                let Some(Loaded { change, content }) = loaded.get() else {
                    return message("Loading…");
                };
                match content {
                    Content::Text { old, new, .. } => diff_view()
                        .old_value(old)
                        .new_value(new)
                        .language(change.file_name().to_owned())
                        .layout(layout)
                        .classes(palette::diff())
                        .flex_1()
                        .into_element(),
                    Content::Properties(changes) => properties(changes),
                    Content::Notice(notice) => message(notice),
                }
            }))
    })
    .otherwise(|| {
        centered()
            .child(
                text("Everything is up to date")
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(caption("This working copy has no local changes."))
    })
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
    let change = computed(move || match loaded.error() {
        // The last loaded diff is of another change.
        Some(_) => state.current(),
        None => loaded.get().map(|l| l.change),
    });
    let path = move || change.get().map_or_else(String::new, |c| c.path);
    let detail = move || {
        let Some(change) = change.get() else {
            return String::new();
        };
        let mut detail = change.kind.label().to_owned();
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
                        view()
                            .flex_row()
                            .p(px(2.0))
                            .rounded(px(7.0))
                            .bg(palette::panel())
                            .border_1()
                            .border_color(palette::border())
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
    button()
        .on_press(move || layout.set(value))
        .selected(move || layout.get() == value)
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(5.0))
        .hover(|s| s.bg(palette::hover()))
        .selected_style(|s| s.bg(palette::selected()))
        .child(text(label).text_xs().font_weight(FontWeight::MEDIUM))
}
