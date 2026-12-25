//! Ignoring what isn't versioned, and seeing what is ignored.

use std::{collections::HashMap, rc::Rc};

use nsh_base::{radio, radio_group};
use nsh_core::{EllipsizeMode, prelude::*};

use super::{
    State, action, caption,
    commit::{note, words},
    in_background, palette,
    prompts::asking,
    revert::compact,
    tools::cancel,
};
use crate::svn::{Change, ChangeKind, Ignored, Reach, Reason, Rule, SvnError};

/// Where a rule counts, in words.
fn place(rule: &Rule) -> String {
    let folder = match rule.folder.as_str() {
        "." => "the opened folder",
        folder => folder,
    };
    match rule.below {
        true => format!("in {folder} and everywhere below"),
        false => format!("in {folder}"),
    }
}

/// What a strip calls it.
pub fn title(rule: &Rule) -> String {
    format!("{} {}", rule.pattern, place(rule))
}

fn items(count: usize) -> String {
    match count {
        1 => "1 item".to_owned(),
        n => format!("{n} items"),
    }
}

/// Chooses the rule for the unversioned item of `change`.
pub fn sheet(state: State, change: Change) -> AnyElement {
    let tools = state.tools;
    let root = state.folder.get_untracked().unwrap_or_default();
    let is_folder = change.on_disk(&root).is_dir();
    let changes = untracked(|| state.snapshot.get()).map(|s| s.changes);
    let changes = changes.unwrap_or_default();
    let choices: Vec<(Reach, Rule, usize)> = [Reach::Item, Reach::Extension, Reach::Below]
        .into_iter()
        .filter_map(|reach| {
            let rule = Rule::new(&change, reach, is_folder)?;
            let hidden = rule.hidden(&changes).len();
            Some((reach, rule, hidden))
        })
        .collect();
    let picked = signal(0usize);
    let name = change.file_name().to_owned();
    let options = choices
        .iter()
        .enumerate()
        .map(|(at, (reach, rule, hidden))| {
            let label = match reach {
                Reach::Item if is_folder => format!("This folder: {name}"),
                Reach::Item => format!("This file: {name}"),
                Reach::Extension => format!("All {} files in this folder", rule.pattern),
                Reach::Below => format!("All {} files in this folder and below", rule.pattern),
            };
            let on = move || picked.get() == at;
            let detail = format!(
                "{}: {}  ·  hides {} now",
                rule.property(),
                rule.pattern,
                items(*hidden)
            );
            radio()
                .checked(on)
                .on_change(move |_: &bool| picked.set(at))
                .accessibility_label(format!("{label}, {detail}"))
                .test_id(match reach {
                    Reach::Item => "ignore-item",
                    Reach::Extension => "ignore-extension",
                    Reach::Below => "ignore-below",
                })
                .flex_row()
                .items_center()
                .gap_3()
                .p_3()
                .rounded(px(8.0))
                .border_1()
                .border_color(move || {
                    if on() {
                        palette::accent()
                    } else {
                        palette::border()
                    }
                })
                .hover(|s| s.bg(palette::hover()))
                .child(dot(on))
                .child(
                    view()
                        .flex_1()
                        .child(
                            text(label)
                                .text_sm()
                                .number_of_lines(1)
                                .text_overflow(EllipsizeMode::Middle),
                        )
                        .child(caption(detail).text_xs().number_of_lines(2)),
                )
                .into_element()
        });
    let folder = match change.folder() {
        "" => "the opened folder".to_owned(),
        folder => folder.to_owned(),
    };
    let body = view()
        .child(
            radio_group()
                .accessibility_label("What to ignore")
                .gap_2()
                .children(options),
        )
        .child(note(
            move || {
                format!(
                    "The rule is a property of {folder}, so it is a local change there. Commit it to share it. The rules that are there stay as they are, and Undo takes this one back."
                )
            },
            palette::muted(),
        ));
    let buttons = view().child(cancel(state, "Cancel")).child(
        action("Ignore", false, move || {
            let (_, rule, _) = &choices[picked.get_untracked()];
            tools.close();
            state.change_rule(rule.clone(), true);
        })
        .test_id("sheet-ignore"),
    );
    asking(
        tools.first,
        move || tools.close(),
        "What do you want to ignore?",
        500.0,
        body,
        buttons,
    )
}

/// The round mark of a choice.
fn dot(on: impl Fn() -> bool + Copy + 'static) -> impl IntoElement {
    view()
        .size(px(16.0))
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || {
            if on() {
                palette::accent()
            } else {
                palette::control()
            }
        })
        .child(
            view()
                .size(px(8.0))
                .rounded(px(4.0))
                .bg(palette::accent())
                .opacity(move || if on() { 1.0_f32 } else { 0.0 }),
        )
}

/// Why the item of `change` can't be ignored.
pub fn versioned(state: State, change: &Change) -> AnyElement {
    let tools = state.tools;
    let (why, how) = match change.kind {
        ChangeKind::Added | ChangeKind::Replaced => (
            "It is marked to be added to the repository, and an ignore rule only hides what Subversion doesn't know.",
            "Revert it first. It stays on your disk as an unversioned file, which can be ignored.",
        ),
        _ => (
            "It is in the repository, and an ignore rule only hides what Subversion doesn't know. With a rule for it, its changes would still show.",
            "To ignore it, it first has to be deleted from the repository. Then everyone loses it with their next update. To keep a change of your own out of a commit, leave it unticked.",
        ),
    };
    let body = view()
        .child(
            text(change.path.clone())
                .text_sm()
                .font_weight(FontWeight::MEDIUM),
        )
        .child(caption(why).test_id("versioned-why"))
        .child(caption(how));
    let buttons = view().child(cancel(state, "Close"));
    asking(
        tools.first,
        move || tools.close(),
        "This can't be ignored",
        460.0,
        body,
        buttons,
    )
}

/// The ignored items, with why.
pub fn ignored(state: State) -> AnyElement {
    let tools = state.tools;
    let found = resource(
        move || Some((state.client.get()?, state.folder.get()?)),
        |(client, root), _| async move {
            let found = in_background(move |cancel| client.ignored(&root, cancel)).await?;
            Ok::<Rc<Vec<Ignored>>, SvnError>(Rc::new(found))
        },
    );
    let rows = computed(move || found.get().unwrap_or_default());
    // How many each rule hides.
    let hidden = computed(move || {
        rows.with(|rows| {
            let mut hidden: HashMap<Rule, usize> = HashMap::new();
            for item in rows.iter() {
                if let Reason::Rule(rule) = &item.reason {
                    *hidden.entry(rule.clone()).or_default() += 1;
                }
            }
            Rc::new(hidden)
        })
    });
    let row = move |at: usize| {
        let Some(item) = rows.with(|rows| rows.get(at).cloned()) else {
            return view().into_element();
        };
        let (why, rule) = match item.reason {
            Reason::Rule(rule) => {
                let count = hidden.with(|hidden| hidden.get(&rule).copied().unwrap_or(1));
                let why = format!("{}  ·  hides {}", title(&rule), items(count));
                (why, Some(rule))
            }
            Reason::Above(pattern) => (
                format!("{pattern}, a rule on a folder above the opened one"),
                None,
            ),
            Reason::Settings => ("The Subversion settings of this computer".to_owned(), None),
        };
        view()
            .h(px(48.0))
            .flex_row()
            .items_center()
            .gap_3()
            .px_2()
            .child(
                view()
                    .flex_1()
                    .child(
                        text(item.path.clone())
                            .text_sm()
                            .number_of_lines(1)
                            .text_overflow(EllipsizeMode::Middle),
                    )
                    .child(
                        caption(why)
                            .text_xs()
                            .number_of_lines(1)
                            .text_overflow(EllipsizeMode::Middle),
                    ),
            )
            .children(rule.map(|rule| {
                compact("Stop ignoring", move || {
                    tools.close();
                    state.change_rule(rule.clone(), false);
                })
                .accessibility_label(format!("Stop ignoring {}", item.path))
            }))
            .into_element()
    };
    let body = view()
        .child(caption(
            "\"Stop ignoring\" takes away the whole rule, so everything it hides shows again.",
        ))
        .child(dynamic(move || {
            if let Some(error) = found.error() {
                return words(error.to_string()).into_element();
            }
            if found.loading() {
                return caption("Looking for ignored files…").into_element();
            }
            if rows.with(|rows| rows.is_empty()) {
                return caption("Nothing is ignored here.")
                    .test_id("nothing-ignored")
                    .into_element();
            }
            list(
                move || rows.with(|rows| rows.len()),
                move |at| dynamic(move || row(at.index())),
            )
            .estimated_item_size(px(48.0))
            .test_id("ignored-list")
            .h(px(300.0))
            .into_element()
        }));
    let buttons = view().child(cancel(state, "Close"));
    asking(
        tools.first,
        move || tools.close(),
        "Ignored files",
        620.0,
        body,
        buttons,
    )
}
