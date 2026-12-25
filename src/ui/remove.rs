//! Moving what isn't versioned to the Recycle Bin: the exact list first.

use std::{collections::HashSet, rc::Rc};

use nsh_base::checkbox;
use nsh_core::{EllipsizeMode, prelude::*};

use super::{
    State, action, caption,
    commit::{tick_box, words},
    in_background, palette,
    prompts::asking,
    tools::{Message, cancel},
};
use crate::svn::{Loose, Recycled, SvnError};

/// How large something is, in the units that Windows shows.
fn size(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["bytes", "KB", "MB", "GB"] {
        if size < 1000.0 {
            return match unit {
                "bytes" => format!("{bytes} bytes"),
                _ if size < 10.0 => format!("{size:.1} {unit}"),
                _ => format!("{size:.0} {unit}"),
            };
        }
        size /= 1024.0;
    }
    format!("{size:.1} TB")
}

fn count(items: usize) -> String {
    match items {
        1 => "1 item".to_owned(),
        n => format!("{n} items"),
    }
}

/// What a row says under the path.
fn describe(item: &Loose) -> String {
    let mut words = match (item.folder, item.files) {
        (false, _) => size(item.size),
        (true, 0) => "Empty folder".to_owned(),
        (true, 1) => format!("Folder with 1 file, {}", size(item.size)),
        (true, n) => format!("Folder with {n} files, {}", size(item.size)),
    };
    if item.ignored {
        words.push_str("  ·  ignored");
    }
    if item.nested {
        words.push_str("  ·  holds a working copy or repository");
    }
    words
}

pub fn sheet(state: State) -> AnyElement {
    let tools = state.tools;
    let ticked = signal(HashSet::<String>::new());
    let found = resource(
        move || Some((state.client.get()?, state.folder.get()?)),
        move |(client, root), _| async move {
            let found = in_background(move |cancel| client.loose(&root, cancel)).await?;
            // What a rule hides was hidden for a reason.
            let plain = found.iter().filter(|item| !item.ignored && !item.nested);
            ticked.set(plain.map(|item| item.path.clone()).collect());
            Ok::<Rc<Vec<Loose>>, SvnError>(Rc::new(found))
        },
    );
    let rows = computed(move || found.get().unwrap_or_default());
    let picked = computed(move || {
        ticked.with(|ticked| {
            rows.with(|rows| {
                let rows = rows.iter().filter(|item| ticked.contains(&item.path));
                rows.fold((0, 0), |(count, size), item| (count + 1, size + item.size))
            })
        })
    });
    let row = move |at: usize| {
        let Some(item) = rows.with(|rows| rows.get(at).cloned()) else {
            return view().into_element();
        };
        let (path, about) = (item.path.clone(), describe(&item));
        let on = {
            let path = path.clone();
            computed(move || ticked.with(|ticked| ticked.contains(&path)))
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
            .accessibility_label(format!("Remove {path}, {about}"))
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
                            .child(caption(about).text_xs().number_of_lines(1)),
                    ),
            )
            .into_element()
    };
    let body = view()
        .child(caption(
            "Only what is ticked goes, and only to the Recycle Bin. What doesn't fit there stays where it is.",
        ))
        .child(dynamic(move || {
            if let Some(error) = found.error() {
                return words(error.to_string()).into_element();
            }
            if found.loading() {
                return caption("Looking for unversioned files…").into_element();
            }
            if rows.with(|rows| rows.is_empty()) {
                return caption("There is nothing unversioned here.")
                    .test_id("nothing-loose")
                    .into_element();
            }
            list(
                move || rows.with(|rows| rows.len()),
                move |at| dynamic(move || row(at.index())),
            )
            .estimated_item_size(px(48.0))
            .test_id("loose-list")
            .h(px(300.0))
            .into_element()
        }));
    let label = move || match picked.get() {
        (0, _) => "Move to the Recycle Bin".to_owned(),
        (n, bytes) => format!("Move {} ({}) to the Recycle Bin", count(n), size(bytes)),
    };
    let start = move || {
        let items: Vec<Loose> = untracked(|| {
            let rows = rows.get();
            let rows = rows.iter();
            ticked.with(|ticked| rows.filter(|i| ticked.contains(&i.path)).cloned().collect())
        });
        tools.close();
        state.work(
            "Moving files to the Recycle Bin…",
            move |client, root| client.recycle(&root, &items),
            move |result: Result<Recycled, SvnError>| match result {
                Ok(done) => {
                    let fine = done.left.is_empty();
                    tools.say(told(done));
                    fine
                }
                Err(error) => {
                    tools.say(Message {
                        title: "Nothing was moved to the Recycle Bin".to_owned(),
                        bad: true,
                        detail: error.to_string(),
                        ..Message::default()
                    });
                    false
                }
            },
        );
    };
    let buttons = view().child(cancel(state, "Cancel")).child(
        action(label, false, start)
            .disabled(move || picked.get().0 == 0)
            .test_id("recycle"),
    );
    asking(
        tools.first,
        move || tools.close(),
        "Remove unversioned files",
        620.0,
        body,
        buttons,
    )
}

fn told(done: Recycled) -> Message {
    let left = done.left.iter().map(|(path, why)| format!("{path}: {why}"));
    let left: Vec<String> = left.collect();
    Message {
        title: match (done.moved.len(), left.len()) {
            (0, _) => "Nothing was moved to the Recycle Bin".to_owned(),
            (moved, 0) => format!("Moved {} to the Recycle Bin", count(moved)),
            (moved, left) => format!(
                "Moved {} to the Recycle Bin, and left {}",
                count(moved),
                count(left)
            ),
        },
        bad: !left.is_empty(),
        advice: match left.is_empty() {
            true => "Restore them from there if you need them again.".to_owned(),
            false => "What is named here is still where it was.".to_owned(),
        },
        detail: left.join("\n"),
        ..Message::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_described() {
        let item = |folder, files, size| Loose {
            folder,
            files,
            size,
            ..Loose::default()
        };
        assert_eq!(describe(&item(false, 1, 12)), "12 bytes");
        assert_eq!(describe(&item(true, 0, 0)), "Empty folder");
        let nested = Loose {
            ignored: true,
            nested: true,
            ..item(true, 2, 3 << 20)
        };
        assert_eq!(
            describe(&nested),
            "Folder with 2 files, 3.0 MB  ·  ignored  ·  holds a working copy or repository"
        );
        assert_eq!(size(999), "999 bytes");
        assert_eq!(size(1000), "1.0 KB");
        assert_eq!(size(5 << 40), "5.0 TB");
    }
}
