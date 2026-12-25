//! The conflict that is picked: both versions, what to take from them, and the result.

use std::{
    cell::RefCell,
    collections::HashMap,
    env,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use nsh_base::{
    DiffAnnotation, DiffSide, alert_dialog, diff_view,
    editor::{
        Editor, EditorApi, EditorDecoration, EditorEdit, EditorOverviewRulerLane,
        EditorOverviewRulerMark, EditorPosition, EditorRange, editor,
    },
    resizable_panel, v_resizable,
};
use nsh_core::{
    EllipsizeMode,
    element::{ComponentRef, Owner, Stored},
    prelude::*,
};

use super::{
    State, Tab, action, caption, centered,
    commit::{note, words},
    in_background, palette, revert, segment, segments, tools,
};
use crate::{
    merge::{self, Left, Merge},
    svn::{
        ChangeKind, Choice, Conflict, Part, Resolution, ResolveError, ResolveProblem, Shape, Side,
        SvnError,
    },
};

/// Longer texts open the editor only when asked, and without colors: both take memory
/// for a second copy.
const LONG: usize = 512 * 1024;

/// How many of the original lines show beside a conflict.
const ORIGINAL: usize = 4;

/// What the user decided for one file so far.
#[derive(Clone)]
struct Draft(Rc<Inner>);

struct Inner {
    path: String,
    conflict: Conflict,
    /// The text and its conflicts, if it is one.
    merge: Option<RefCell<Merge>>,
    /// Counts the changes of `merge`.
    version: Signal<u32>,
    /// The file to keep, if it can't be merged.
    whole: Signal<Option<Side>>,
    touched: Signal<bool>,
    /// The file on disk is no longer what this is about.
    stale: Signal<bool>,
}

impl PartialEq for Draft {
    fn eq(&self, other: &Draft) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Draft {
    fn new(path: String, conflict: Conflict) -> Draft {
        let merge = match &conflict.shape {
            Shape::Text(merged) => Some(RefCell::new(Merge::new(merged.parts()))),
            _ => None,
        };
        Draft(Rc::new(Inner {
            path,
            conflict,
            merge,
            version: signal(0),
            whole: signal(None),
            touched: signal(false),
            stale: signal(false),
        }))
    }

    /// Reads the text, again after each change.
    fn with<R: Default>(&self, read: impl FnOnce(&Merge) -> R) -> R {
        self.0.version.get();
        self.0
            .merge
            .as_ref()
            .map_or_else(R::default, |merge| read(&merge.borrow()))
    }

    fn changed(&self) {
        let Some(merge) = &self.0.merge else { return };
        let touched = merge.borrow().touched();
        batch(|| {
            self.0.version.update(|version| *version += 1);
            self.0.touched.set(touched);
        });
    }

    fn choose(&self, which: Range<usize>, choice: Choice, shown: ComponentRef<Editor>) {
        let Some(merge) = &self.0.merge else { return };
        let edits = merge.borrow_mut().choose(which, choice);
        if let Some(api) = shown.api::<EditorApi>() {
            let place = |(line, column)| EditorPosition::new(line, column);
            let edits = edits.into_iter().map(|edit| {
                EditorEdit::new(
                    EditorRange::new(place(edit.start), place(edit.end)),
                    edit.text,
                )
            });
            api.edit(edits.collect());
        }
        // After the edit, so the tints are of the text that is there.
        self.changed();
    }

    fn typed(&self, text: &str) {
        let Some(merge) = &self.0.merge else { return };
        let news = merge.borrow_mut().typed(text);
        if news {
            self.changed();
        }
    }

    /// What to write, once everything is decided.
    fn resolution(&self) -> Option<Resolution> {
        match &self.0.merge {
            Some(merge) => {
                let merge = merge.borrow();
                (merge.left() == Left::Nothing).then(|| merge.resolution())
            }
            None => self.0.whole.get_untracked().map(Resolution::Whole),
        }
    }
}

#[derive(Clone, PartialEq)]
enum Stage {
    Idle,
    Running,
    Failed { path: String, error: ResolveError },
    Done { path: String, kept: PathBuf },
}

/// The conflicts being resolved. Every part is a handle, as in [`State`].
#[derive(Clone, Copy)]
pub struct Resolve {
    drafts: Signal<HashMap<String, Draft>>,
    stage: Signal<Stage>,
    /// The user asked to close the window while a result was written.
    closing: Signal<bool>,
    /// The app's owner: a draft must outlive the panel that shows it.
    owner: Stored<Owner>,
}

impl Resolve {
    pub fn new() -> Resolve {
        Resolve {
            drafts: signal(HashMap::new()),
            stage: signal(Stage::Idle),
            closing: signal(false),
            owner: stored(Owner::current()),
        }
    }

    pub fn running(self) -> bool {
        self.stage.with(|s| *s == Stage::Running)
    }

    /// How many files have choices that are not written yet.
    pub fn unfinished(self) -> usize {
        self.drafts
            .with(|drafts| drafts.values().filter(|d| d.0.touched.get()).count())
    }

    pub fn folder_changed(self) {
        self.drafts.set(HashMap::new());
        self.stage.set(Stage::Idle);
    }

    /// Something newer has to be said.
    pub fn hide_outcome(self) {
        if self
            .stage
            .with_untracked(|s| matches!(s, Stage::Done { .. }))
        {
            self.stage.set(Stage::Idle);
        }
    }

    /// The user asked to close the window. It waits for a result being written, and
    /// asks before choices are lost.
    pub fn close_pressed(self, state: State) {
        if untracked(|| self.running()) {
            self.closing.set(true);
        } else if untracked(|| !state.busy() && self.unfinished() > 0) {
            spawn(async move {
                if self.may_leave("Close Ultra SVN?", "Close").await {
                    state.window.with(|window| window.close());
                }
            });
        }
    }

    /// Whether the choices that are not written yet may be lost.
    pub async fn may_leave(self, title: &'static str, leave: &'static str) -> bool {
        let files = match untracked(|| self.unfinished()) {
            0 => return true,
            1 => "1 file".to_owned(),
            n => format!("{n} files"),
        };
        let shown = alert_dialog()
            .title(title)
            .description(format!(
                "Your choices for {files} in conflict are not saved yet, and will be lost."
            ))
            .cancel("stay", "Go back")
            .destructive("leave", leave)
            .show();
        shown
            .await
            .is_ok_and(|answer| answer.action.as_deref() == Some("leave"))
    }

    /// Takes in what was read of the conflict at `path`. Choices that were made stay.
    fn read(self, path: &str, conflict: Conflict) {
        let known = self.drafts.with_untracked(|d| d.get(path).cloned());
        if let Some(Draft(known)) = known {
            let same = known.conflict.same_as(&conflict);
            if same || known.touched.get_untracked() {
                known.stale.set(!same);
                return;
            }
        }
        let owner = self.owner.with(|owner| *owner);
        let draft = owner.run(|| Draft::new(path.to_owned(), conflict));
        self.drafts.update(|drafts| {
            // Nothing is lost with the others, and each holds a text.
            drafts.retain(|_, draft| draft.0.touched.get_untracked());
            drafts.insert(path.to_owned(), draft);
        });
    }

    fn forget(self, path: &str) {
        self.drafts.update(|drafts| {
            drafts.remove(path);
        });
    }
}

/// Where the versions from before a resolve or a revert go: `%LOCALAPPDATA%\app.ultra.svn\kept`.
/// The settings are in `%APPDATA%`, which can be copied between computers.
pub fn kept_folder() -> Option<PathBuf> {
    let data = nsh_core::data_dir()?;
    let local = || {
        let roaming = env::var_os("APPDATA")?;
        let inside = data.strip_prefix(roaming).ok()?;
        Some(Path::new(&env::var_os("LOCALAPPDATA")?).join(inside))
    };
    Some(local().unwrap_or_else(|| data.clone()).join("kept"))
}

impl State {
    fn start_resolve(self, draft: Draft) {
        let resolve = self.resolve;
        let (Some(client), Some(root), Some(resolution)) =
            (self.client.get(), self.folder.get(), draft.resolution())
        else {
            return;
        };
        let path = draft.0.path.clone();
        let Some(kept) = kept_folder() else {
            let error = ResolveError {
                problem: ResolveProblem::NotKept,
                detail: "There is no folder for settings.".to_owned(),
            };
            resolve.stage.set(Stage::Failed { path, error });
            return;
        };
        resolve.stage.set(Stage::Running);
        let conflict = draft.0.conflict.clone();
        let owner = resolve.owner.with(|owner| *owner);
        owner.run(|| {
            spawn(async move {
                let at = path.clone();
                // Not `in_background`: that ends `svn` when its future is dropped.
                let result =
                    blocking(move || client.resolve(&root, &at, &conflict, &resolution, &kept))
                        .await
                        .unwrap_or_else(|e| Err(ResolveError::from(SvnError::Io(e.to_string()))));
                self.finish_resolve(path, result);
            });
        });
    }

    fn finish_resolve(self, path: String, result: Result<PathBuf, ResolveError>) {
        let resolve = self.resolve;
        let closing = resolve.closing.get_untracked();
        let done = result.is_ok();
        batch(|| {
            resolve.closing.set(false);
            // After `NotRecorded` the result is in the file, and is read from there.
            if !matches!(&result, Err(e) if e.problem != ResolveProblem::NotRecorded) {
                resolve.forget(&path);
            }
            resolve.stage.set(match result {
                Ok(kept) => {
                    // It stays in view, also when it was the first one by itself.
                    if self.picked.with_untracked(Option::is_none) {
                        self.picked.set(Some(path.clone()));
                    }
                    Stage::Done { path, kept }
                }
                Err(error) => Stage::Failed { path, error },
            });
            self.snapshot.refetch();
            if done {
                self.ask_again();
            }
        });
        if closing && done && untracked(|| resolve.unfinished()) == 0 {
            self.window.with(|window| window.close());
        }
    }

    /// The next item in conflict after `path`, or the first one.
    fn next_conflict(self, path: &str) -> Option<String> {
        let changes = self.snapshot.get()?.changes;
        let mut found = changes
            .iter()
            .filter(|c| c.kind == ChangeKind::Conflicted && c.path != path);
        let first = found.clone().next();
        let next = found.find(|c| c.path.as_str() > path).or(first)?;
        Some(next.path.clone())
    }
}

/// Says that a conflict was resolved, until something else is picked.
pub fn outcome(state: State) -> impl IntoElement {
    let done = computed(move || match state.resolve.stage.get() {
        Stage::Done { path, kept }
            if state.tab.get() == Tab::Changes
                && state.picked.with(|p| p.as_ref() == Some(&path)) =>
        {
            Some((path, kept))
        }
        _ => None,
    });
    dynamic(move || {
        let Some((path, kept)) = done.get() else {
            return view().into_element();
        };
        let next = {
            let path = path.clone();
            computed(move || state.next_conflict(&path))
        };
        view()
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
                        text(format!("Resolved {path}"))
                            .test_id("resolved")
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::added())
                            .number_of_lines(1)
                            .text_overflow(EllipsizeMode::Middle),
                    )
                    .child(note(
                        || "The versions from before are kept for 30 days.".to_owned(),
                        palette::muted(),
                    )),
            )
            .child(small("Show them", move || revert::show(kept.clone())))
            .child(when(
                move || next.with(Option::is_some),
                move || {
                    small("Next conflict", move || {
                        state.picked.set(next.get_untracked());
                    })
                },
            ))
            .into_element()
    })
}

pub fn small(label: &'static str, on_press: impl Fn() + 'static) -> nsh_base::ButtonElement {
    action(label, false, on_press).px_3().py(px(6.0))
}

/// The conflict of the item at `path`.
pub fn panel(state: State, path: String) -> impl IntoElement {
    let resolve = state.resolve;
    let source = path.clone();
    let loaded = resource(
        move || {
            // Again with every refresh.
            state.snapshot.get()?;
            Some((state.client.get()?, state.folder.get()?, source.clone()))
        },
        move |(client, folder, path), _| async move {
            let at = path.clone();
            let conflict =
                in_background(move |cancel| client.conflict(&folder, &at, cancel)).await?;
            resolve.read(&path, conflict);
            Ok::<_, SvnError>(())
        },
    );
    let draft = computed(move || resolve.drafts.with(|d| d.get(&path).cloned()));
    dynamic(move || {
        if let Some(draft) = draft.get() {
            // Built once: another editor would have no undo and no focus.
            return untracked(|| conflict(state, draft, move || loaded.refetch()));
        }
        let words = loaded.error().map(|error| error.to_string());
        centered()
            .child(caption(words.unwrap_or_else(|| "Loading…".to_owned())))
            .into_element()
    })
}

fn conflict(state: State, draft: Draft, reload: impl Fn() + Clone + 'static) -> AnyElement {
    let shown = component_ref::<Editor>();
    let shape = &draft.0.conflict.shape;
    let body = match shape {
        Shape::Text(merged) => texts(state, &draft, merged.editable(), shown),
        Shape::Whole { mine, theirs } => whole(state, &draft, *mine, *theirs),
        Shape::Property => elsewhere("Its properties are in conflict."),
        Shape::TextAndProperty => elsewhere("Its text and its properties are both in conflict."),
        Shape::Tree(story) => elsewhere(story),
    };
    let supported = matches!(shape, Shape::Text(_) | Shape::Whole { .. });
    view()
        .flex_1()
        .child(header(state, &draft, shown))
        .child(body)
        .children(supported.then(|| footer(state, &draft, reload)))
        .into_element()
}

/// A conflict that Ultra SVN can't resolve yet.
fn elsewhere(story: &str) -> AnyElement {
    centered()
        .child(
            text("Ultra SVN can't resolve this one yet")
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(caption(story.to_owned()).text_center().max_w(px(520.0)))
        .child(
            caption("Resolve it with TortoiseSVN or svn, then press Refresh.")
                .text_center()
                .max_w(px(520.0)),
        )
        .into_element()
}

/// Their version, by its revision.
fn theirs(draft: &Draft) -> String {
    match draft.0.conflict.revision {
        Some(revision) => format!("Theirs, r{revision}"),
        None => "Theirs".to_owned(),
    }
}

fn header(state: State, draft: &Draft, shown: ComponentRef<Editor>) -> impl IntoElement {
    let count = draft.with(|merge| merge.regions().len());
    let detail = match (&draft.0.conflict.shape, count) {
        (Shape::Text(_), 0) => "In conflict, with no marks in the text".to_owned(),
        (Shape::Text(_), 1) => "1 conflict. Everything else is merged.".to_owned(),
        (Shape::Text(_), n) => format!("{n} conflicts. Everything else is merged."),
        (Shape::Whole { .. }, _) => "In conflict. It can't be merged as text.".to_owned(),
        _ => "In conflict".to_owned(),
    };
    let all = |label, choice| {
        let draft = draft.clone();
        small(label, move || draft.choose(0..count, choice, shown)).disabled(move || state.busy())
    };
    view()
        .h(px(56.0))
        .flex_row()
        .items_center()
        .gap_2()
        .px_4()
        .border_b_1()
        .border_color(palette::border())
        .child(
            view()
                .flex_1()
                .child(
                    text(draft.0.path.clone())
                        .test_id("diff-path")
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .number_of_lines(1)
                        .text_overflow(EllipsizeMode::Middle),
                )
                .child(caption(detail).text_xs().number_of_lines(1)),
        )
        .children((count > 1).then(|| all("All mine", Choice::Mine)))
        .children((count > 1).then(|| all("All theirs", Choice::Theirs)))
        .children((count > 1).then(|| all("All both", Choice::Both)))
}

/// The lines under which the conflicts of `parts` show their buttons, in the text with
/// all of mine and in the one with all of theirs.
fn places(parts: &[Part]) -> Vec<(u32, u32)> {
    let mut found = Vec::new();
    let (mut left, mut right) = (0, 0);
    for part in parts {
        match part {
            Part::Same(text) => {
                let lines = text.lines().count();
                left += lines;
                right += lines;
            }
            Part::Conflict { mine, theirs, .. } => {
                let mine: Vec<_> = mine.lines().collect();
                let theirs: Vec<_> = theirs.lines().collect();
                // The diff may fold away what both end with.
                let ends = mine.iter().rev().zip(theirs.iter().rev());
                let same = ends.take_while(|(a, b)| a == b).count();
                let last = |start: usize, len: usize| (start + len - same).saturating_sub(1) as u32;
                found.push((last(left, mine.len()), last(right, theirs.len())));
                left += mine.len();
                right += theirs.len();
            }
        }
    }
    found
}

fn texts(state: State, draft: &Draft, editable: bool, shown: ComponentRef<Editor>) -> AnyElement {
    let (parts, len) = match &draft.0.conflict.shape {
        Shape::Text(merged) => {
            let parts = merged.parts();
            (parts, draft.with(|merge| merge.text().len()))
        }
        _ => return view().into_element(),
    };
    let marked = parts.iter().any(|p| matches!(p, Part::Conflict { .. }));
    let result = {
        let draft = draft.clone();
        move || result(state, &draft, shown)
    };
    if !marked {
        // Somebody took the marks out already. Then there is only the text.
        return if editable {
            result()
        } else {
            view().flex_1().into_element()
        };
    }
    let both = sides(state, draft, &parts, shown);
    if !editable {
        return view()
            .flex_1()
            .child(both)
            .child(
                caption(
                    "The result can't be typed in here: this file mixes line ends, or isn't UTF-8. A choice keeps every byte.",
                )
                .text_xs()
                .px_4()
                .py_2(),
            )
            .into_element();
    }
    let editing = signal(len <= LONG);
    v_resizable()
        .flex_1()
        .handle_style(|s| s.bg(palette::border()))
        .handle_accessibility_label("Resize the result")
        .child(resizable_panel().child(both))
        .child(when(
            move || editing.get(),
            move || {
                resizable_panel()
                    .size(px(260.0))
                    .size_range(px(96.0)..px(2000.0))
                    .child(result())
            },
        ))
        .child(when(
            move || !editing.get(),
            move || {
                resizable_panel()
                    .size(px(52.0))
                    .min_size(px(52.0))
                    .fixed(true)
                    .child(
                        view()
                            .p_2()
                            .flex_row()
                            .child(small("Edit the result", move || editing.set(true))),
                    )
            },
        ))
        .into_element()
}

/// Both versions beside each other, with the choices under each conflict.
fn sides(
    state: State,
    draft: &Draft,
    parts: &[Part],
    shown: ComponentRef<Editor>,
) -> impl IntoElement {
    let originals: Rc<Vec<String>> = Rc::new(
        parts
            .iter()
            .filter_map(|part| match part {
                Part::Conflict { base, .. } => Some(original(base)),
                Part::Same(_) => None,
            })
            .collect(),
    );
    let places = places(parts).into_iter().enumerate();
    let annotations: Vec<_> = places
        .flat_map(|(at, (left, right))| {
            [(DiffSide::Old, left), (DiffSide::New, right)].map(|(side, line)| {
                let mut annotation = DiffAnnotation::default();
                let of = if side == DiffSide::Old {
                    "choose"
                } else {
                    "was"
                };
                annotation.id = format!("{of}-{at}").into();
                annotation.side = side;
                annotation.line = line;
                annotation
            })
        })
        .collect();
    // Versions that differ only in what doesn't show would be folded away.
    let same = |part: &Part| matches!(part, Part::Conflict { mine, theirs, .. } if mine == theirs);
    let title = |label: String| {
        text(label)
            .flex_1()
            .px_4()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .number_of_lines(1)
    };
    let name = draft.0.path.rsplit('/').next().unwrap_or_default();
    let draft = draft.clone();
    view()
        .flex_1()
        .child(
            view()
                .flex_row()
                .py(px(6.0))
                .bg(palette::panel())
                .border_b_1()
                .border_color(palette::border())
                .child(title("Mine".to_owned()).text_color(palette::mine()))
                .child(title(theirs(&draft)).text_color(palette::theirs())),
        )
        .child(
            diff_view()
                .old_value(SharedString::from(merge::side(parts, Choice::Mine)))
                .new_value(SharedString::from(merge::side(parts, Choice::Theirs)))
                .language(name.to_owned())
                .expand_all(parts.iter().any(same))
                // Its tint of the line numbers is red, and has no class.
                .background(false)
                .classes(palette::conflict())
                .annotations(annotations)
                .render_annotation(move |annotation: &DiffAnnotation| {
                    let (of, at) = annotation.id.split_once('-').unwrap_or_default();
                    let at = at.parse().unwrap_or(0);
                    if of == "choose" {
                        choices(state, &draft, at, shown).into_element()
                    } else {
                        text(originals[at].clone())
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(palette::muted())
                            .into_element()
                    }
                })
                .flex_1(),
        )
}

/// What was there before both changes, in a few lines.
fn original(base: &str) -> String {
    let count = base.lines().count();
    if count == 0 {
        return "Before both: nothing".to_owned();
    }
    let mut lines: Vec<_> = base.lines().take(ORIGINAL).collect();
    let more = match count - lines.len() {
        0 => String::new(),
        1 => "and 1 more line".to_owned(),
        n => format!("and {n} more lines"),
    };
    if !more.is_empty() {
        lines.push(&more);
    }
    format!("Before both:\n{}", lines.join("\n"))
}

fn choices(
    state: State,
    draft: &Draft,
    at: usize,
    shown: ComponentRef<Editor>,
) -> impl IntoElement {
    let now = {
        let draft = draft.clone();
        computed(move || draft.with(|merge| merge.regions().get(at).map(|region| region.state)))
    };
    let is = move |choice| move || now.get() == Some(merge::State::Chosen(choice));
    let take = |label: &'static str, choice, id: &str| {
        let draft = draft.clone();
        segment(label, is(choice), move || {
            draft.choose(at..at + 1, choice, shown);
        })
        .disabled(move || state.busy())
        .accessibility_label(format!("{label}, conflict {}", at + 1))
        .test_id(&format!("{id}-{}", at + 1))
    };
    let state_words = move || match now.get() {
        Some(merge::State::Open) => "Not decided yet",
        Some(merge::State::ByHand) => "Edited by hand",
        _ => "",
    };
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        // The diff's own font is for code.
        .font_family("Segoe UI, sans-serif")
        .child(
            segments()
                .child(take("Mine", Choice::Mine, "mine"))
                .child(take("Theirs", Choice::Theirs, "theirs"))
                .child(take("Mine, theirs", Choice::Both, "both"))
                .child(take("Theirs, mine", Choice::BothSwapped, "swapped")),
        )
        .child(
            text(state_words)
                .text_xs()
                .text_color(move || match now.get() {
                    Some(merge::State::Open) => palette::deleted(),
                    _ => palette::muted(),
                }),
        )
}

/// The text as it will be written.
fn result(state: State, draft: &Draft, shown: ComponentRef<Editor>) -> AnyElement {
    let start = untracked(|| draft.with(|merge| merge.text().to_owned()));
    let colors = start.len() <= LONG;
    let name = draft.0.path.rsplit('/').next().unwrap_or_default();
    let tints = {
        let draft = draft.clone();
        move || draft.with(decorations)
    };
    let typed = {
        let draft = draft.clone();
        move |text: &SharedString| draft.typed(text)
    };
    view()
        .flex_1()
        .child(
            view()
                .flex_row()
                .gap_3()
                .px_4()
                .py(px(6.0))
                .bg(palette::panel())
                .border_b_1()
                .border_color(palette::border())
                .child(text("Result").text_xs().font_weight(FontWeight::SEMIBOLD))
                .child(caption("Type here to change it. Ctrl+Z undoes.").text_xs()),
        )
        .child(
            editor()
                .default_value(SharedString::from(start))
                .language(name.to_owned())
                .highlighting(colors)
                .read_only(move || state.busy())
                .decorations(tints)
                .on_change(typed)
                .classes(palette::editor())
                .accessibility_label("Result")
                .test_id("result")
                .component_ref(&shown)
                .flex_1(),
        )
        .into_element()
}

fn decorations(merge: &Merge) -> Vec<EditorDecoration> {
    let regions = merge.regions().iter().zip(merge.lines());
    regions
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(region, lines)| {
            let (line, mark) = palette::region(region.state);
            let mut ruler = EditorOverviewRulerMark::default();
            ruler.lane = EditorOverviewRulerLane::Full;
            ruler.class = Some(mark.into());
            let mut decoration = EditorDecoration::default();
            // To the end of the last line, and not the start of the one after it.
            decoration.range = EditorRange::new(
                EditorPosition::new(lines.start, 0),
                EditorPosition::new(lines.end - 1, u32::MAX),
            );
            decoration.line_class = Some(line.into());
            decoration.overview_ruler = Some(ruler);
            decoration
        })
        .collect()
}

/// Two files of which one is kept.
fn whole(state: State, draft: &Draft, mine: u64, theirs_size: u64) -> AnyElement {
    let chosen = draft.0.whole;
    let touched = draft.0.touched;
    let card = |title: String, size: u64, side: Side, id: &'static str| {
        nsh_base::button()
            .on_press(move || {
                batch(|| {
                    chosen.set(Some(side));
                    touched.set(true);
                });
            })
            .selected(move || chosen.get() == Some(side))
            .disabled(move || state.busy())
            .test_id(id)
            .w(px(220.0))
            .p_4()
            .gap_1()
            .rounded(px(10.0))
            .border_1()
            .border_color(move || {
                if chosen.get() == Some(side) {
                    palette::accent()
                } else {
                    palette::border()
                }
            })
            .hover(|s| s.bg(palette::hover()))
            .selected_style(|s| s.bg(palette::selected()))
            .child(text(title).text_sm().font_weight(FontWeight::SEMIBOLD))
            .child(caption(bytes(size)).text_xs())
    };
    centered()
        .child(caption("Which one do you want to keep?"))
        .child(
            view()
                .flex_row()
                .gap_3()
                .child(card("Mine".to_owned(), mine, Side::Mine, "keep-mine"))
                .child(card(
                    theirs(draft),
                    theirs_size,
                    Side::Theirs,
                    "keep-theirs",
                )),
        )
        .into_element()
}

fn bytes(size: u64) -> String {
    match size {
        1 => "1 byte".to_owned(),
        0..1024 => format!("{size} bytes"),
        1024..1_048_576 => format!("{:.1} KB", size as f64 / 1024.0),
        _ => format!("{:.1} MB", size as f64 / 1_048_576.0),
    }
}

fn footer(state: State, draft: &Draft, reload: impl Fn() + Clone + 'static) -> impl IntoElement {
    let resolve = state.resolve;
    let left = {
        let draft = draft.clone();
        computed(move || match &draft.0.merge {
            Some(_) => draft.with(|merge| Some(merge.left())),
            None => draft.0.whole.get().map(|_| Left::Nothing),
        })
    };
    let stale = draft.0.stale;
    let ready =
        computed(move || left.get() == Some(Left::Nothing) && !stale.get() && !state.busy());
    let words_left = move || match left.get() {
        _ if resolve.running() => "Writing the result…".to_owned(),
        None => "Not decided yet".to_owned(),
        Some(Left::Nothing) => "Everything is decided".to_owned(),
        Some(Left::Conflicts(1)) => "1 conflict left to decide".to_owned(),
        Some(Left::Conflicts(n)) => format!("{n} conflicts left to decide"),
        Some(Left::Markers) => {
            "There are still lines with <<<<<<< or >>>>>>> in the text. Take them out first."
                .to_owned()
        }
    };
    let error = {
        let path = draft.0.path.clone();
        move || match resolve.stage.get() {
            Stage::Failed { path: at, error } if at == path => Some(error),
            _ => None,
        }
    };
    let again = {
        let path = draft.0.path.clone();
        move || {
            resolve.forget(&path);
            resolve.stage.set(Stage::Idle);
            reload();
        }
    };
    let finish = {
        let draft = draft.clone();
        move || {
            if ready.get_untracked() {
                state.start_resolve(draft.clone());
            }
        }
    };
    let press = finish.clone();
    view()
        .px_4()
        .py_3()
        .gap_2()
        .border_t_1()
        .border_color(palette::border())
        .bg(palette::panel())
        .child(dynamic(move || {
            // The file that changed has its own words below.
            let shown = error().filter(|e| e.problem != ResolveProblem::Changed);
            let Some(error) = shown else {
                return view().into_element();
            };
            // Subversion's own words only ask for the cleanup that the button does.
            let locked = error.problem == ResolveProblem::WorkingCopyLocked;
            let detail = (!locked && !error.detail.is_empty()).then(|| words(error.detail));
            let clean_up = locked.then(|| {
                tools::clean_up_button(state, "Clean up and try again", finish.clone())
            });
            view()
                .gap_1()
                .child(
                    note(
                        move || error.problem.explanation().to_owned(),
                        palette::deleted(),
                    )
                    .test_id("resolve-error")
                    .font_weight(FontWeight::SEMIBOLD),
                )
                .children(detail)
                .children(clean_up.map(|button| view().items_start().child(button)))
                .into_element()
        }))
        .child(when(
            move || stale.get(),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        note(
                            || {
                                "This file changed on disk since you started. Nothing was written. Load it again to go on; your choices here are then lost."
                                    .to_owned()
                            },
                            palette::deleted(),
                        )
                        .test_id("stale")
                        .flex_1(),
                    )
                    .child(small("Load it again", again.clone()))
            },
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    note(words_left, palette::muted())
                        .test_id("left")
                        .flex_1(),
                )
                .child(
                    action("Mark as resolved", true, press)
                        .disabled(move || !ready.get())
                        .test_id("resolve"),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buttons_are_under_the_last_line_that_differs() {
        let conflict = |mine: &str, theirs: &str| Part::Conflict {
            mine: mine.into(),
            base: String::new(),
            theirs: theirs.into(),
        };
        let same = |text: &str| Part::Same(text.into());
        let parts = [
            conflict("", "t\n"),
            same("a\nb\n"),
            conflict("m\nend\n", "t\nu\nend\n"),
            conflict("m", "t"),
        ];
        // Without lines of its own, under the line before.
        assert_eq!(places(&parts), [(0, 0), (2, 4), (4, 6)]);
    }

    #[test]
    fn the_original_is_cut_short() {
        assert_eq!(original(""), "Before both: nothing");
        assert_eq!(original("a\nb\n"), "Before both:\na\nb");
        assert_eq!(
            original("1\n2\n3\n4\n5\n6\n"),
            "Before both:\n1\n2\n3\n4\nand 2 more lines"
        );
    }
}
