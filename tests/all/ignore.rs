//! Ignore rules on real working copies.

use std::fs;

use crate::common::{Fixture, client};
use ultra_svn::svn::{
    Cancel, Change, ChangeKind, Reach, Reason, RevertProblem, Rule, RuleChange, SvnBackend,
};

fn changes(fixture: &Fixture) -> Vec<Change> {
    client().status(&fixture.wc, &Cancel::default()).unwrap()
}

fn unversioned(fixture: &Fixture) -> Vec<String> {
    changes(fixture)
        .into_iter()
        .filter(|c| c.kind == ChangeKind::Unversioned)
        .map(|c| c.path)
        .collect()
}

fn rule(fixture: &Fixture, path: &str, reach: Reach) -> Rule {
    let changes = changes(fixture);
    let change = changes.iter().find(|c| c.path == path).unwrap();
    Rule::new(change, reach, fixture.wc.join(path).is_dir()).unwrap()
}

fn ignore(fixture: &Fixture, path: &str, reach: Reach) -> RuleChange {
    let rule = rule(fixture, path, reach);
    let hidden = rule.hidden(&changes(fixture)).len();
    let before = unversioned(fixture).len();
    let done = client().change_rule(&fixture.wc, &rule, true).unwrap();
    // What was promised is what happened.
    assert_eq!(before - unversioned(fixture).len(), hidden, "{rule:?}");
    done.unwrap()
}

/// The value of a property, byte for byte.
fn value(fixture: &Fixture, name: &str, folder: &str) -> String {
    let xml = fixture.svn(&["propget", "--xml", name, folder]);
    let xml = xml.replace("\r\n", "\n");
    match xml.split_once(&format!("name=\"{name}\">")) {
        Some((_, rest)) => rest.split_once("</property>").unwrap().0.to_owned(),
        None => String::new(),
    }
}

fn set(fixture: &Fixture, name: &str, folder: &str, text: &str) {
    let file = fixture.wc.with_file_name("value");
    fs::write(&file, text).unwrap();
    let file = file.display().to_string();
    fixture.svn(&[
        "propset",
        "--encoding",
        "UTF-8",
        "--file",
        &file,
        name,
        folder,
    ]);
}

fn fixture() -> Fixture {
    let fixture = Fixture::empty();
    fs::create_dir_all(fixture.wc.join("d/e")).unwrap();
    fixture.write("d/e/kept.txt", "kept\n");
    fixture.write("d/versioned.log", "log\n");
    fixture.commit_all();
    for path in ["d/a.log", "d/b.log", "d/e/c.log", "top.log", "d/A.LOG"] {
        // On this disk `A.LOG` is a name of its own only when there is no `a.log`.
        let path = if path == "d/A.LOG" { "d/Z.LOG" } else { path };
        fixture.write(path, "log\n");
    }
    fixture
}

#[test]
fn each_reach_hides_what_it_says() {
    let fixture = fixture();
    ignore(&fixture, "d/a.log", Reach::Item);
    assert_eq!(
        unversioned(&fixture),
        ["d/Z.LOG", "d/b.log", "d/e/c.log", "top.log"]
    );
    ignore(&fixture, "d/b.log", Reach::Extension);
    assert_eq!(unversioned(&fixture), ["d/Z.LOG", "d/e/c.log", "top.log"]);
    ignore(&fixture, "top.log", Reach::Below);
    assert_eq!(unversioned(&fixture), ["d/Z.LOG"]);
    // A versioned file is never hidden.
    fixture.write("d/versioned.log", "changed\n");
    assert!(
        changes(&fixture)
            .iter()
            .any(|c| c.path == "d/versioned.log")
    );
}

#[test]
fn rules_that_were_there_stay_and_undo_brings_them_back_exactly() {
    let fixture = fixture();
    // An odd order, an empty line, spaces, other scripts, and no line end at the end.
    let old = "*.zip\n\n lead.txt\nnaïve.x\n日本.x\n*.bak *.x\nb";
    set(&fixture, "svn:ignore", "d", old);
    set(&fixture, "svn:global-ignores", "d", old);
    fixture.write("d/日本.log", "log\n");
    for (reach, name) in [
        (Reach::Item, "svn:ignore"),
        (Reach::Below, "svn:global-ignores"),
    ] {
        // `svn` ends the last line itself when a rule is set.
        let was = value(&fixture, name, "d");
        assert_eq!(was.trim_end(), old);
        let done = ignore(&fixture, "d/日本.log", reach);
        let pattern = &done.rule.pattern;
        assert_eq!(value(&fixture, name, "d"), format!("{old}\n{pattern}\n"));
        // Once more is nothing to do.
        let svn = client();
        let again = svn.change_rule(&fixture.wc, &done.rule, true).unwrap();
        assert_eq!(again, None);
        svn.undo_rule(&fixture.wc, &done).unwrap();
        assert_eq!(value(&fixture, name, "d"), was);
    }
}

#[test]
fn undo_takes_away_a_property_that_was_not_there() {
    let fixture = fixture();
    let done = ignore(&fixture, "top.log", Reach::Item);
    assert_eq!(changes(&fixture)[0].kind, ChangeKind::Properties);
    client().undo_rule(&fixture.wc, &done).unwrap();
    assert_eq!(fixture.svn(&["proplist", "."]), "");
}

#[test]
fn undo_refuses_after_another_change() {
    let fixture = fixture();
    let done = ignore(&fixture, "top.log", Reach::Item);
    set(&fixture, "svn:ignore", ".", "top.log\nlater\n");
    let error = client().undo_rule(&fixture.wc, &done).unwrap_err();
    assert_eq!(error.problem, RevertProblem::RuleChangedAfter);
    assert_eq!(value(&fixture, "svn:ignore", "."), "top.log\nlater\n");
}

#[test]
fn strange_names_are_ignored_as_they_are() {
    let fixture = Fixture::empty();
    let names = [
        "[a].txt",
        "a.txt",
        "at@2.txt",
        " lead.txt",
        "#x.txt",
        "!n.txt",
        "{c}.txt",
        "-r.txt",
        "日本 é.txt",
    ];
    for name in names {
        fixture.write(name, "x");
    }
    for (at, name) in names.iter().enumerate().filter(|(at, _)| *at != 1) {
        ignore(&fixture, name, Reach::Item);
        assert!(!unversioned(&fixture).contains(&(*name).to_owned()));
        let left = names.len() - at - usize::from(at == 0);
        assert!(unversioned(&fixture).len() <= left);
    }
    assert_eq!(unversioned(&fixture), ["a.txt"]);
}

#[test]
fn a_folder_with_a_strange_name_takes_rules() {
    let fixture = Fixture::empty();
    let folder = "日本 a@1";
    fs::create_dir(fixture.wc.join(folder)).unwrap();
    fixture.write(&format!("{folder}/kept.txt"), "x");
    fixture.commit_all();
    fixture.write(&format!("{folder}/x.log"), "x");
    let done = ignore(&fixture, &format!("{folder}/x.log"), Reach::Extension);
    let found = client().ignored(&fixture.wc, &Cancel::default()).unwrap();
    assert_eq!(found[0].path, format!("{folder}/x.log"));
    assert_eq!(found[0].reason, Reason::Rule(done.rule));
}

#[test]
fn ignored_items_say_why_and_come_back() {
    let fixture = fixture();
    set(&fixture, "svn:global-ignores", ".", "*.log\n");
    set(&fixture, "svn:ignore", "d", "a.*\nother\n");
    // The settings of every Subversion hide this one.
    fixture.write("d/x.o", "x");
    let svn = client();
    let found = |folder: &str| {
        let folder = fixture.wc.join(folder);
        let found = svn.ignored(&folder, &Cancel::default()).unwrap();
        found
            .into_iter()
            .map(|i| (i.path, i.reason))
            .collect::<Vec<_>>()
    };
    let rule = |folder: &str, below, pattern: &str| {
        Reason::Rule(Rule {
            folder: folder.into(),
            below,
            pattern: pattern.into(),
        })
    };
    let below = rule(".", true, "*.log");
    assert_eq!(
        found("."),
        [
            ("d/a.log".to_owned(), rule("d", false, "a.*")),
            ("d/b.log".to_owned(), below.clone()),
            ("d/e/c.log".to_owned(), below.clone()),
            ("d/x.o".to_owned(), Reason::Settings),
            ("top.log".to_owned(), below),
        ]
    );
    // In a folder below, the rule is out of reach.
    assert_eq!(
        found("d/e"),
        [("c.log".to_owned(), Reason::Above("*.log".into()))]
    );

    let Reason::Rule(own) = rule("d", false, "a.*") else {
        unreachable!()
    };
    let done = svn.change_rule(&fixture.wc, &own, false).unwrap().unwrap();
    assert_eq!(value(&fixture, "svn:ignore", "d"), "other\n");
    svn.undo_rule(&fixture.wc, &done).unwrap();
    assert_eq!(value(&fixture, "svn:ignore", "d"), "a.*\nother\n");
}

#[test]
fn a_locked_working_copy_keeps_its_rules() {
    let fixture = fixture();
    let rule = rule(&fixture, "top.log", Reach::Item);
    let mut halfway = fixture.update_halfway();
    halfway.cut_off();
    let error = client().change_rule(&fixture.wc, &rule, true).unwrap_err();
    assert_eq!(error.problem, RevertProblem::WorkingCopyLocked);
}
