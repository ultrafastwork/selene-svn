//! The list of changes, with its filter.

use std::rc::Rc;

use nsh_base::{button, checkbox, input};
use nsh_core::{EllipsizeMode, element::color, prelude::*};

use super::{
    State, caption,
    commit::{self, tick_box},
    palette,
};
use crate::svn::Change;

const ROW: f32 = 44.0;

pub fn panel(state: State) -> impl IntoElement {
    let rows = computed(move || {
        let changes = state.snapshot.get().map(|s| s.changes).unwrap_or_default();
        let filter = state.filter.get().trim().to_lowercase();
        if filter.is_empty() {
            return changes;
        }
        Rc::new(
            changes
                .iter()
                .filter(|c| c.path.to_lowercase().contains(&filter))
                .cloned()
                .collect(),
        )
    });
    let total = move || state.snapshot.get().map_or(0, |s| s.changes.len());
    let count = move || match (rows.with(|r| r.len()), total()) {
        (shown, total) if shown != total => format!("{shown} of {total} changes"),
        (_, 1) => "1 change".to_owned(),
        (_, total) => format!("{total} changes"),
    };
    let current = computed(move || state.current().map(|c| c.path));
    // Of the changes that show: how many can be ticked, and how many are.
    let ticks = computed(move || {
        rows.with(|rows| {
            rows.iter()
                .filter(|c| c.kind.can_commit())
                .fold((0, 0), |(all, on), c| {
                    (all + 1, on + usize::from(state.commit.is_ticked(c)))
                })
        })
    });
    let all = move || ticks.with(|(all, on)| *all > 0 && on == all);
    let some = move || ticks.with(|(all, on)| *on > 0 && on < all);
    let ticked = computed(move || {
        state.snapshot.with(|s| {
            s.map_or(0, |s| {
                let changes = s.changes.iter();
                changes.filter(|c| state.commit.is_ticked(c)).count()
            })
        })
    });
    let hidden = move || ticked.get().saturating_sub(ticks.get().1);
    view()
        .flex_1()
        .child(
            view()
                .p_3()
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        // In line with the boxes of the rows.
                        .px_1()
                        .child(
                            checkbox()
                                .checked(all)
                                .indeterminate(some)
                                .disabled(move || ticks.get().0 == 0 || state.commit.running())
                                .on_change(move |on: &bool| {
                                    rows.with_untracked(|rows| {
                                        state.commit.tick(&rows.iter().collect::<Vec<_>>(), *on);
                                    });
                                })
                                .accessibility_label("Select all changes shown")
                                .test_id("select-all")
                                .hit_slop(Edges::all(px(8.0)))
                                .disabled_style(|s| s.opacity(0.35))
                                .child(tick_box(all, some)),
                        )
                        .child(caption(count).text_xs().flex_1())
                        .child(
                            caption(move || match ticked.get() {
                                0 => String::new(),
                                count => format!("{count} selected"),
                            })
                            .text_xs(),
                        ),
                )
                .child(
                    input()
                        .value(state.filter)
                        .on_change(move |text: &str| state.filter.set(text.to_owned()))
                        .placeholder("Filter by path")
                        .auto_correct(false)
                        .test_id("filter")
                        .text_sm()
                        .text_color(palette::foreground())
                        .placeholder_color(move || color(palette::muted()))
                        .px_3()
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(palette::border())
                        .bg(palette::background()),
                ),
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
            .empty(view().p_4().items_center().child(caption(move || {
                if total() == 0 {
                    "No local changes"
                } else {
                    "No paths match"
                }
            })))
            .test_id("changes")
            .flex_1(),
        )
        .child(commit::panel(state, hidden))
}

fn row(
    state: State,
    current: Memo<Option<String>>,
    change: Memo<Option<Change>>,
) -> impl IntoElement {
    let show = move |part: fn(&Change) -> String| {
        move || change.with(|c| c.as_ref().map(part).unwrap_or_default())
    };
    let letter_color = move || {
        change.with(|c| {
            c.as_ref()
                .map_or(palette::muted(), |c| palette::change(c.kind))
        })
    };
    let is_current = move || {
        change.with(|c| c.is_some() && c.as_ref().map(|c| &c.path) == current.get().as_ref())
    };
    let ticked =
        computed(move || change.with(|c| c.as_ref().is_some_and(|c| state.commit.is_ticked(c))));
    let blocked = move || change.with(|c| c.as_ref().is_some_and(|c| !c.kind.can_commit()));
    let label = move |of: fn(&Change) -> String| {
        move || change.with(|c| c.as_ref().map(|c| SharedString::from(of(c))))
    };
    let mark = computed(move || {
        change.with(|c| {
            state
                .locks
                .with(|locks| locks.get(&c.as_ref()?.path).cloned())
        })
    });
    let spoken = move || {
        change.with(|c| {
            c.as_ref().map(|c| {
                let what = format!("{}, {}", c.path, c.kind.label());
                SharedString::from(match mark.get() {
                    Some(mark) => format!("{what}, {}", mark.words().0),
                    None => what,
                })
            })
        })
    };
    view()
        .h(px(ROW))
        .flex_row()
        .items_center()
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
            checkbox()
                .checked(ticked)
                .disabled(move || blocked() || state.commit.running())
                .on_change(move |on: &bool| {
                    change.with_untracked(|c| {
                        if let Some(c) = c {
                            state.commit.tick(&[c], *on);
                        }
                    });
                })
                .accessibility_label(label(|c| format!("Commit {}", c.path)))
                .h(px(ROW))
                .justify_center()
                .px_2()
                .disabled_style(|s| s.opacity(0.35))
                .child(tick_box(move || ticked.get(), || false)),
        )
        .child(
            button()
                .on_press(move || state.picked.set(change.get().map(|c| c.path)))
                .selected(is_current)
                .accessibility_label(spoken)
                .h(px(ROW))
                .flex_1()
                .flex_row()
                .items_center()
                .gap_3()
                .pr_2()
                .child(
                    text(show(|c| c.kind.letter().to_owned()))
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
                            text(show(|c| c.file_name().to_owned()))
                                .text_sm()
                                .number_of_lines(1),
                        )
                        .child(when(
                            move || {
                                change.with(|c| c.as_ref().is_some_and(|c| !c.folder().is_empty()))
                            },
                            move || {
                                text(show(|c| c.folder().to_owned()))
                                    .text_xs()
                                    .text_color(palette::muted())
                                    .number_of_lines(1)
                                    .text_overflow(EllipsizeMode::Middle)
                            },
                        )),
                )
                .child(when(
                    move || mark.with(Option::is_some),
                    move || {
                        text(move || {
                            mark.with(|m| m.as_ref().map_or(String::new(), |m| m.words().0))
                        })
                        .test_id("lock-mark")
                        .max_w(px(120.0))
                        .text_xs()
                        .number_of_lines(1)
                        .text_color(move || {
                            mark.with(|m| m.as_ref().map_or(palette::muted(), |m| m.color()))
                        })
                    },
                )),
        )
}
