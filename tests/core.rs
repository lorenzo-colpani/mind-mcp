mod common;

use common::project_with_named_home;
use mind_mcp::db::{self, Patch, Plan, TodoPatch};
use mind_mcp::snapshot;
use mind_mcp::state;
use mind_mcp::tools;

fn plan(name: &str, status: &str) -> Plan {
    Plan {
        id: 0,
        name: name.into(),
        title: format!("title of {name}"),
        branch: format!("feat/{name}"),
        status: status.into(),
        done_at: String::new(),
        merge_commit: String::new(),
        goal: format!("goal of {name}"),
        context: String::new(),
        definition_of_done: String::new(),
        review_type: "deep".into(),
    }
}

fn memory_db() -> rusqlite::Connection {
    db::open(std::path::Path::new(":memory:")).unwrap()
}

/// A project rooted at `root`, isolated from the real state home: the
/// registry lands in a per-repo temp state home (named after the repo
/// dir, which every test owns exclusively).
fn test_project(root: &std::path::Path) -> state::Project {
    project_with_named_home(root)
}

#[test]
fn valid_name_rules() {
    assert!(state::valid_name("location-resources"));
    assert!(state::valid_name("a1"));
    assert!(!state::valid_name(""));
    assert!(!state::valid_name("Upper"));
    assert!(!state::valid_name("-lead"));
    assert!(!state::valid_name("has space"));
}

#[test]
fn insert_and_get_roundtrip() {
    let conn = memory_db();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();
    let got = db::get(&conn, "alpha").unwrap().unwrap();
    assert_eq!(got.title, "title of alpha");
    assert_eq!(got.goal, "goal of alpha");
    assert_eq!(got.review_type, "deep");
    assert!(db::get(&conn, "nope").unwrap().is_none());
}

#[test]
fn insert_rejects_bad_review_type() {
    let conn = memory_db();
    let mut p = plan("alpha", "pending");
    p.review_type = "casual".into();
    assert!(db::insert(&conn, &p).is_err());
}

#[test]
fn update_only_touches_provided_fields() {
    let conn = memory_db();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();
    db::update(
        &conn,
        "alpha",
        &Patch {
            title: Some("new title"),
            review_type: Some("quick"),
            ..Default::default()
        },
    )
    .unwrap();
    let got = db::get(&conn, "alpha").unwrap().unwrap();
    assert_eq!(got.title, "new title");
    assert_eq!(got.review_type, "quick");
    assert_eq!(got.status, "pending");
    assert_eq!(got.branch, "feat/alpha");
    assert_eq!(got.goal, "goal of alpha");
    assert!(got.done_at.is_empty());
    // The id was assigned on insert and stays stable across updates.
    let id = got.id;
    assert!(id > 0);
    db::update(
        &conn,
        "alpha",
        &Patch {
            title: Some("third title"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(db::get(&conn, "alpha").unwrap().unwrap().id, id);
}

#[test]
fn done_at_is_automatic_and_clears_on_reopen() {
    let conn = memory_db();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();

    // Non-done updates never stamp a date.
    db::update(
        &conn,
        "alpha",
        &Patch {
            status: Some("in_progress"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(db::get(&conn, "alpha").unwrap().unwrap().done_at.is_empty());

    // The done transition stamps the date automatically.
    db::update(
        &conn,
        "alpha",
        &Patch {
            status: Some("done"),
            ..Default::default()
        },
    )
    .unwrap();
    let done_at = db::get(&conn, "alpha").unwrap().unwrap().done_at;
    assert!(!done_at.is_empty(), "done_at must be set on completion");

    // Reopening clears it; completing again re-stamps.
    db::update(
        &conn,
        "alpha",
        &Patch {
            status: Some("pending"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(db::get(&conn, "alpha").unwrap().unwrap().done_at.is_empty());
    db::update(
        &conn,
        "alpha",
        &Patch {
            status: Some("done"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!db::get(&conn, "alpha").unwrap().unwrap().done_at.is_empty());
}

#[test]
fn ids_are_stable_and_never_reused() {
    let conn = memory_db();
    db::insert(&conn, &plan("a", "pending")).unwrap();
    db::insert(&conn, &plan("b", "pending")).unwrap();
    db::insert(&conn, &plan("c", "pending")).unwrap();
    let id_a = db::get(&conn, "a").unwrap().unwrap().id;
    let id_c = db::get(&conn, "c").unwrap().unwrap().id;
    assert!(id_a < id_c);

    // Removing a plan never frees its id for reuse.
    db::delete(&conn, "b").unwrap();
    db::insert(&conn, &plan("d", "pending")).unwrap();
    let id_d = db::get(&conn, "d").unwrap().unwrap().id;
    assert!(
        id_d > id_c,
        "new ids must continue past deleted rows: {id_d} vs {id_c}"
    );
    assert_eq!(db::get(&conn, "a").unwrap().unwrap().id, id_a);

    // Rename keeps the id: identity moves, the handle survives.
    db::rename(&conn, "a", "renamed").unwrap();
    assert_eq!(db::get(&conn, "renamed").unwrap().unwrap().id, id_a);
}

#[test]
fn unlock_scores_rank_gateway_plans_first() {
    let conn = memory_db();
    // Graph: root unlocks mid1 and mid2; mid1 unlocks leaf1; leaf plans
    // unlock nothing. A done plan in the chain adds no score.
    for (name, status) in [
        ("root", "pending"),
        ("mid1", "pending"),
        ("mid2", "pending"),
        ("leaf1", "pending"),
        ("leaf2", "pending"),
        ("done-gate", "done"),
        ("through-done", "pending"),
    ] {
        db::insert(&conn, &plan(name, status)).unwrap();
    }
    db::set_deps(&conn, "mid1", &["root".into()]).unwrap();
    db::set_deps(&conn, "mid2", &["root".into()]).unwrap();
    db::set_deps(&conn, "leaf1", &["mid1".into()]).unwrap();
    db::set_deps(&conn, "done-gate", &["root".into()]).unwrap();
    db::set_deps(&conn, "through-done", &["done-gate".into()]).unwrap();

    let scores = db::unlock_scores(&conn).unwrap();
    // root: mid1, mid2, leaf1 (through mid1). done-gate adds nothing —
    // it is already done, and traversal stops there, so through-done is
    // never reached or counted.
    assert_eq!(scores.get("root"), Some(&3));
    assert_eq!(scores.get("mid1"), Some(&1)); // leaf1
    assert_eq!(scores.get("mid2"), Some(&0));
    assert_eq!(scores.get("leaf1"), Some(&0));
    assert_eq!(scores.get("through-done"), Some(&0));
    assert!(!scores.contains_key("done-gate"));
}

#[test]
fn priority_sort_actives_first_then_score_then_done() {
    let mut scores = std::collections::HashMap::new();
    scores.insert("big-gateway".to_string(), 5);
    scores.insert("small".to_string(), 1);
    scores.insert("nothing".to_string(), 0);

    let p = |name: &str, status: &str, id: i64| Plan {
        id,
        name: name.into(),
        title: String::new(),
        branch: String::new(),
        status: status.into(),
        done_at: String::new(),
        merge_commit: String::new(),
        goal: String::new(),
        context: String::new(),
        definition_of_done: String::new(),
        review_type: "none".into(),
    };
    let plans = vec![
        p("small", "pending", 4),
        p("shipped", "done", 2),
        p("wip", "in_progress", 3),
        p("nothing", "pending", 5),
        p("big-gateway", "pending", 6),
    ];
    let order: Vec<String> = db::priority_sort(plans, &scores)
        .iter()
        .map(|p| p.name.clone())
        .collect();
    // Active first (id asc), pending by score desc (id asc on ties),
    // done last.
    assert_eq!(
        order,
        vec!["wip", "big-gateway", "small", "nothing", "shipped"]
    );
}

#[test]
fn set_deps_rejects_unknown_and_cycles() {
    let conn = memory_db();
    db::insert(&conn, &plan("a", "pending")).unwrap();
    db::insert(&conn, &plan("b", "pending")).unwrap();

    // Unknown target.
    assert!(db::set_deps(&conn, "a", &["ghost".into()]).is_err());

    // a -> b is fine.
    db::set_deps(&conn, "a", &["b".into()]).unwrap();
    assert_eq!(db::deps_of(&conn, "a").unwrap(), vec!["b"]);

    // b -> a closes the cycle.
    assert!(db::set_deps(&conn, "b", &["a".into()]).is_err());

    // Self-dependency.
    assert!(db::set_deps(&conn, "a", &["a".into()]).is_err());

    // Replacement clears previous deps.
    db::set_deps(&conn, "a", &[]).unwrap();
    assert!(db::deps_of(&conn, "a").unwrap().is_empty());
}

#[test]
fn ready_returns_only_unblocked_pending() {
    let conn = memory_db();
    for (name, status) in [
        ("done-dep", "done"),
        ("blocked", "pending"),
        ("free", "pending"),
        ("wip", "in_progress"),
    ] {
        db::insert(&conn, &plan(name, status)).unwrap();
    }
    db::set_deps(&conn, "blocked", &["done-dep".into()]).unwrap();
    db::set_deps(&conn, "wip", &["done-dep".into()]).unwrap();

    // blocked waits on a pending dep below.
    db::insert(&conn, &plan("unfin", "pending")).unwrap();
    db::set_deps(&conn, "blocked", &["unfin".into()]).unwrap();

    let names: Vec<String> = db::ready(&conn)
        .unwrap()
        .iter()
        .map(|p| p.name.clone())
        .collect();
    assert!(names.contains(&"free".to_string()));
    assert!(!names.contains(&"blocked".to_string()));
    assert!(!names.contains(&"wip".to_string()));
    assert!(!names.contains(&"done-dep".to_string()));
}

#[test]
fn delete_cascades_dep_edges_todos_notes() {
    let conn = memory_db();
    db::insert(&conn, &plan("a", "pending")).unwrap();
    db::insert(&conn, &plan("b", "pending")).unwrap();
    db::set_deps(&conn, "a", &["b".into()]).unwrap();
    db::todo_add(&conn, "b", "step").unwrap();
    db::note_add(&conn, "b", "note").unwrap();
    db::delete(&conn, "b").unwrap();
    assert!(db::deps_of(&conn, "a").unwrap().is_empty());
    assert!(db::todos_of(&conn, "b").unwrap().is_empty());
    assert!(db::notes_of(&conn, "b").unwrap().is_empty());
}

#[test]
fn rename_follows_edges_both_ways() {
    let conn = memory_db();
    for name in ["upstream", "mid", "downstream"] {
        db::insert(&conn, &plan(name, "pending")).unwrap();
    }
    // mid -> upstream (outgoing edge), downstream -> mid (incoming edge).
    db::set_deps(&conn, "mid", &["upstream".into()]).unwrap();
    db::set_deps(&conn, "downstream", &["mid".into()]).unwrap();

    db::rename(&conn, "mid", "core").unwrap();

    assert!(db::get(&conn, "mid").unwrap().is_none());
    let got = db::get(&conn, "core").unwrap().unwrap();
    assert_eq!(got.title, "title of mid");
    assert_eq!(db::deps_of(&conn, "core").unwrap(), vec!["upstream"]);
    assert_eq!(
        db::dependents_of(&conn, "core").unwrap(),
        vec!["downstream"]
    );
    // The graph is truly rewired: depending on core now closes a cycle
    // through it (upstream <- core <- upstream).
    assert!(db::set_deps(&conn, "upstream", &["core".into()]).is_err());
}

#[test]
fn rename_follows_todos_and_notes() {
    let conn = memory_db();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();
    let t = db::todo_add(&conn, "alpha", "step").unwrap();
    let n = db::note_add(&conn, "alpha", "a finding").unwrap();
    db::rename(&conn, "alpha", "beta").unwrap();
    let todos = db::todos_of(&conn, "beta").unwrap();
    let notes = db::notes_of(&conn, "beta").unwrap();
    assert_eq!(todos.len(), 1);
    assert_eq!(todos[0].plan, "beta");
    assert_eq!(todos[0].id, t);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].plan, "beta");
    assert_eq!(notes[0].id, n);
}

#[test]
fn rename_rejects_unknown_self_bad_and_collision() {
    let conn = memory_db();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();
    db::insert(&conn, &plan("beta", "pending")).unwrap();

    assert!(db::rename(&conn, "ghost", "any").is_err());
    assert!(db::rename(&conn, "alpha", "alpha").is_err());
    assert!(db::rename(&conn, "alpha", "Beta").is_err());
    assert!(db::rename(&conn, "alpha", "-beta").is_err());
    assert!(db::rename(&conn, "alpha", "beta").is_err());
    // Every rejection left the plan untouched.
    assert!(db::get(&conn, "alpha").unwrap().is_some());
}

fn todo(id: i64, text: &str, status: &str) -> db::Todo {
    db::Todo {
        id,
        plan: "alpha".into(),
        text: text.into(),
        status: status.into(),
        sort_order: id,
    }
}

#[test]
fn todo_list_default_shows_open_work_and_hides_done() {
    let todos = vec![
        todo(1, "finished step", "done"),
        todo(2, "running step", "in_progress"),
        todo(3, "queued step", "pending"),
    ];

    let out = tools::render_todo_list("alpha", &todos, None, false);
    assert!(out.contains("## In progress\n\n- running step (id 2)"));
    assert!(out.contains("## Pending\n\n- queued step (id 3)"));
    assert!(!out.contains("## Done"));
    assert!(!out.contains("finished step"));
    assert!(out.contains("1 done hidden; use --all to show them"));
    let progress = out.find("In progress").unwrap();
    let pending = out.find("Pending").unwrap();
    assert!(progress < pending);
}

#[test]
fn todo_list_all_and_explicit_status() {
    let todos = vec![
        todo(1, "finished step", "done"),
        todo(2, "running step", "in_progress"),
        todo(3, "queued step", "pending"),
    ];

    let all = tools::render_todo_list("alpha", &todos, None, true);
    assert!(all.contains("## Done\n\n- finished step (id 1)"));
    assert!(!all.contains("hidden"));
    let done = all.find("Done").unwrap();
    assert!(all.find("Pending").unwrap() < done);

    let only_done = tools::render_todo_list("alpha", &todos, Some("done"), false);
    assert_eq!(only_done, "## Done\n\n- finished step (id 1)");

    let empty = tools::render_todo_list(
        "alpha",
        &[todo(9, "queued", "pending")],
        Some("done"),
        false,
    );
    assert_eq!(empty, "(no done todos)");

    let quiet = tools::render_todo_list("alpha", &[todo(9, "finished", "done")], None, false);
    assert_eq!(quiet, "(no open todos in 'alpha' — 1 done; use --all)");
}

#[test]
fn todo_list_visibility_sections() {
    assert_eq!(
        tools::visible_sections(None, false),
        vec!["in_progress", "pending"]
    );
    assert_eq!(
        tools::visible_sections(None, true),
        vec!["in_progress", "pending", "done"]
    );
    assert_eq!(tools::visible_sections(Some("done"), true), vec!["done"]);
}

#[test]
fn todo_lifecycle() {
    let conn = memory_db();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();
    let t1 = db::todo_add(&conn, "alpha", "first step").unwrap();
    let t2 = db::todo_add(&conn, "alpha", "second step").unwrap();
    assert_eq!(t1 + 1, t2);

    let todos = db::todos_of(&conn, "alpha").unwrap();
    assert_eq!(todos.len(), 2);
    assert_eq!(todos[0].status, "pending");
    assert_eq!(todos[0].sort_order, 1);

    db::todo_edit(
        &conn,
        t1,
        &TodoPatch {
            status: Some("in_progress"),
            ..Default::default()
        },
    )
    .unwrap();
    let todos = db::todos_of(&conn, "alpha").unwrap();
    assert_eq!(todos[0].status, "in_progress");

    db::todo_edit(
        &conn,
        t1,
        &TodoPatch {
            order: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    db::todo_edit(
        &conn,
        t2,
        &TodoPatch {
            order: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    let todos = db::todos_of(&conn, "alpha").unwrap();
    assert_eq!(todos[0].id, t2);
    assert_eq!(todos[1].id, t1);

    db::todo_edit(
        &conn,
        t1,
        &TodoPatch {
            text: Some("rewritten"),
            ..Default::default()
        },
    )
    .unwrap();
    let todos = db::todos_of(&conn, "alpha").unwrap();
    assert_eq!(todos[1].text, "rewritten");

    assert!(
        db::todo_edit(
            &conn,
            t1,
            &TodoPatch {
                status: Some("bogus"),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        db::todo_edit(
            &conn,
            999,
            &TodoPatch {
                ..Default::default()
            }
        )
        .is_err()
    );
    db::todo_remove(&conn, t2).unwrap();
    assert!(db::todos_of(&conn, "alpha").unwrap().len() == 1);
    assert!(db::todo_remove(&conn, t2).is_err());
}

#[test]
fn todos_scoped_to_plan_and_cascade_on_delete() {
    let conn = memory_db();
    db::insert(&conn, &plan("a", "pending")).unwrap();
    db::insert(&conn, &plan("b", "pending")).unwrap();
    db::todo_add(&conn, "a", "a1").unwrap();
    let b1 = db::todo_add(&conn, "b", "b1").unwrap();
    assert_eq!(db::todos_of(&conn, "a").unwrap().len(), 1);
    db::delete(&conn, "b").unwrap();
    assert!(db::todo_remove(&conn, b1).is_err());
}

#[test]
fn notes_append_and_cascade() {
    let conn = memory_db();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();
    let n1 = db::note_add(&conn, "alpha", "decided against a JS fix").unwrap();
    let _n2 = db::note_add(&conn, "alpha", "review flagged X; resolved").unwrap();
    let notes = db::notes_of(&conn, "alpha").unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0].id, n1);
    assert!(!notes[1].created_at.is_empty());
    assert!(db::note_add(&conn, "ghost", "x").is_err());
    db::delete(&conn, "alpha").unwrap();
    // Row is gone; a fresh note on the deleted plan fails.
    assert!(db::note_add(&conn, "alpha", "gone").is_err());
}

// ---------- adopt ----------

const SAMPLE_README: &str = "\
# legacy-plan

**Branch:** `feat/legacy-plan`
**Review:** deep (two independent reviewer subagents)

## Goal

Make the thing work.

## Steps

1. First step, wrapped
   onto two lines.
- second item

## Definition of done

- Tests pass.
- Deep review passes.
";

const SAMPLE_DISCUSSION: &str = "\
# legacy-plan — Discussion

Log decisions and open points here. Append as you work.

## Decisions locked in the design session (2026-08-28)

- **Mechanism: pseudonymization, not deletion.** Person rows stay.

## Open points

None right now.
";

#[test]
fn adopt_imports_folders_and_cleans_up() {
    let repo = std::env::temp_dir().join(format!("mind-adopt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(repo.join("plans/legacy-plan")).unwrap();
    std::fs::create_dir_all(repo.join("plans/ghost-plan")).unwrap();
    std::fs::write(repo.join("plans/legacy-plan/README.md"), SAMPLE_README).unwrap();
    std::fs::write(
        repo.join("plans/legacy-plan/discussion.md"),
        SAMPLE_DISCUSSION,
    )
    .unwrap();
    std::fs::write(repo.join("plans.md"), "# x\n").unwrap();
    std::fs::write(repo.join("plans.yaml"), "plans: []\n").unwrap();

    // A legacy hidden DB with the old schema (progress column, no plan
    // fields) plus one plan row and a dependency edge.
    let legacy_dir = repo.join("legacy-data");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let canon = repo.canonicalize().unwrap();
    let slug: String = canon
        .to_string_lossy()
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect();
    let legacy_db = legacy_dir.join(format!("{slug}.db"));
    let legacy = rusqlite::Connection::open(&legacy_db).unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE plans(
               name TEXT PRIMARY KEY, title TEXT NOT NULL, branch TEXT NOT NULL DEFAULT '',
               status TEXT NOT NULL, progress TEXT NOT NULL DEFAULT '',
               sort_order INTEGER NOT NULL DEFAULT 0, merge_commit TEXT NOT NULL DEFAULT '',
               created_at TEXT NOT NULL DEFAULT (datetime('now')),
               updated_at TEXT NOT NULL DEFAULT (datetime('now')));
             CREATE TABLE plan_deps(
               plan TEXT NOT NULL REFERENCES plans(name) ON DELETE CASCADE,
               depends_on TEXT NOT NULL REFERENCES plans(name) ON DELETE CASCADE,
               PRIMARY KEY(plan, depends_on));
             INSERT INTO plans(name, title, branch, status, progress, sort_order, merge_commit)
               VALUES('legacy-plan', 'Legacy plan', 'feat/legacy-plan', 'in_progress', 'half', 1, '');
             INSERT INTO plans(name, title, branch, status, sort_order, merge_commit)
               VALUES('done-dep', 'Done dep', '', 'done', 0, 'abc1234');
             INSERT INTO plan_deps VALUES('legacy-plan', 'done-dep');",
        )
        .unwrap();

    let project = test_project(&repo);
    let summary = mind_mcp::adopt::run(&project, &legacy_dir).unwrap();

    assert!(summary.contains("1 folder(s)"), "{summary}");
    assert!(summary.contains("2 todo(s)"), "{summary}");
    assert!(summary.contains("2 note(s)"), "{summary}");
    assert!(summary.contains("ghost-plan"), "{summary}");

    let conn = db::open(&project.db_path()).unwrap();
    let p = db::get(&conn, "legacy-plan").unwrap().unwrap();
    assert!(p.id > 0, "migrated legacy rows carry stable ids");
    assert!(p.done_at.is_empty());
    assert_eq!(p.goal, "Make the thing work.");
    assert_eq!(p.definition_of_done, "- Tests pass.\n- Deep review passes.");
    assert_eq!(p.review_type, "deep");
    assert_eq!(p.merge_commit, "");
    assert_eq!(
        db::get(&conn, "done-dep").unwrap().unwrap().merge_commit,
        "abc1234"
    );
    assert_eq!(db::deps_of(&conn, "legacy-plan").unwrap(), vec!["done-dep"]);
    assert!(db::list(&conn, Some("in_progress")).unwrap()[0].name == "legacy-plan");

    let todos = db::todos_of(&conn, "legacy-plan").unwrap();
    assert_eq!(todos.len(), 2);
    assert_eq!(todos[0].text, "First step, wrapped onto two lines.");
    assert!(todos.iter().all(|t| t.status == "pending"));

    let notes = db::notes_of(&conn, "legacy-plan").unwrap();
    assert_eq!(notes.len(), 2);
    assert!(notes[0].text.starts_with("Decisions locked"));
    assert!(notes[1].text.starts_with("Open points"));

    // Folder imported and gone; unknown folder left in place; artifacts gone.
    assert!(!repo.join("plans/legacy-plan").exists());
    assert!(repo.join("plans/ghost-plan").exists());
    assert!(!repo.join("plans.md").exists());
    assert!(!repo.join("plans.yaml").exists());

    // Refuses to run twice.
    assert!(mind_mcp::adopt::run(&project, &legacy_dir).is_err());

    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn adopt_report_type_parsing() {
    // review_from_line accepts only the enum values.
    assert_eq!(
        mind_mcp::adopt::review_from_line("**Review:** deep (two reviewers)"),
        Some("deep".to_string())
    );
    assert_eq!(
        mind_mcp::adopt::review_from_line("**Review:** quick"),
        Some("quick".to_string())
    );
    assert_eq!(
        mind_mcp::adopt::review_from_line("**Review:** none"),
        Some("none".to_string())
    );
    assert_eq!(
        mind_mcp::adopt::review_from_line("**Review:** strict"),
        None
    );
    assert_eq!(mind_mcp::adopt::review_from_line("no marker"), None);
}

// ---------- adopt parsers ----------

#[test]
fn step_items_wraps_and_scopes_bullets() {
    use mind_mcp::adopt::step_items;
    let body = "1. First step, wrapped\n   onto two lines.\n- second item\n   2. Not a new item, just indented.\n* third star item";
    let items = step_items(body);
    assert_eq!(
        items,
        vec![
            "First step, wrapped onto two lines.",
            "second item 2. Not a new item, just indented.",
            "third star item",
        ]
    );
}

#[test]
fn note_blocks_keep_hash_lines_after_first_heading() {
    use mind_mcp::adopt::note_blocks;
    let doc = "# title — dropped\nLog decisions and open points here. Append as you work.\n\n## Decision\n\n- use `#include` guards\n";
    let blocks = note_blocks(doc);
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].starts_with("Decision"));
    assert!(blocks[0].contains("`#include`"));
}

#[test]
fn cut_section_handles_absent_and_fences() {
    use mind_mcp::adopt::cut_section;
    assert_eq!(
        cut_section("## Goal\n\nreal\n", "Goal").as_deref(),
        Some("real")
    );
    assert_eq!(cut_section("no sections", "Goal"), None);
    assert_eq!(
        cut_section("## Goal\n\nempty next\n\n## Goal\n\nsecond\n", "Goal").as_deref(),
        Some("empty next")
    );
    let fenced = "## Steps\n\n```\n## not a heading\n```\n";
    assert_eq!(
        cut_section(fenced, "Steps").as_deref(),
        Some("```\n## not a heading\n```")
    );
}

#[test]
fn extra_sections_catch_unknown_headings() {
    use mind_mcp::adopt::extra_sections;
    let doc = "preamble\n\n## Goal\n\ngoal text\n\n## Open design points\n\n- point one\n- point two\n\n## Steps\n\n1. step\n";
    let out = extra_sections(doc);
    assert!(out.contains("## Open design points"), "{out}");
    assert!(out.contains("- point one"), "{out}");
    assert!(!out.contains("goal text"), "{out}");
    assert!(!out.contains("1. step"), "{out}");
    assert_eq!(extra_sections("## Goal\n\nonly known\n"), "");
}

#[test]
fn adopt_bails_without_legacy_db_but_folders() {
    let repo = std::env::temp_dir().join(format!("mind-adopt-bail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(repo.join("plans/lonely")).unwrap();
    std::fs::write(repo.join("plans/lonely/README.md"), "# x\n").unwrap();
    let project = test_project(&repo);

    let err = mind_mcp::adopt::run(&project, std::path::Path::new("/nonexistent"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("refusing a partial migration"), "{err}");

    // And nothing was created or deleted.
    assert!(!repo.join("plans.db").exists());
    assert!(repo.join("plans/lonely/README.md").exists());
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn adopt_tolerates_empty_registry_from_prior_read() {
    let repo = std::env::temp_dir().join(format!("mind-adopt-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(&repo).unwrap();
    let project = test_project(&repo);

    // A read (mind board / plans_show) on a legacy repo auto-creates an
    // empty plans.db. Adopt must still run.
    let conn = db::open(&project.db_path()).unwrap();
    drop(conn);

    let summary = mind_mcp::adopt::run(&project, std::path::Path::new("/nonexistent")).unwrap();
    assert!(summary.contains("0 folder(s)"), "{summary}");
    assert!(db::open(&project.db_path()).is_ok());
    let _ = std::fs::remove_dir_all(&repo);
}

// ---------- brain ----------

const BRAIN_SAMPLE: &str = "- [git] Squash merge per plan. <!--id:1-->";

#[test]
fn brain_parse_add_edit_remove() {
    let text = format!("{BRAIN_SAMPLE}\n- [rust] Borrow by default. <!--id:3-->\n");
    let lessons = mind_mcp::brain::parse_brain(&text);
    assert_eq!(lessons.len(), 2);
    assert_eq!(lessons[1].tag, "rust");
    assert_eq!(lessons[1].id, 3);
    assert_eq!(mind_mcp::brain::parse_brain("no lessons here").len(), 0);
}

#[test]
fn detail_renders_sections_and_omits_empty() {
    let mut p = plan("alpha", "in_progress");
    p.definition_of_done = "Tests pass.".into();
    let out = mind_mcp::tools::render_detail(
        &p,
        &["dep".into()],
        &[],
        &[db::Todo {
            id: 7,
            plan: "alpha".into(),
            text: "do it".into(),
            status: "done".into(),
            sort_order: 1,
        }],
        &[db::Note {
            id: 9,
            plan: "alpha".into(),
            text: "a note".into(),
            created_at: "2026-08-28 10:00:00".into(),
        }],
    );
    assert!(out.contains("# alpha —"));
    assert!(out.contains("## Goal"));
    assert!(!out.contains("## Context")); // empty -> omitted
    assert!(out.contains("## Definition of done"));
    assert!(out.contains("- [x] do the thing") || out.contains("- [x] do"));
    assert!(out.contains("(id 9)"));
    assert!(out.contains("depends on: dep"));
}

// ---------- plans_show done filter ----------

/// A project whose registry holds two open plans and two done plans.
fn project_with_plans(tag: &str) -> state::Project {
    let repo = std::env::temp_dir().join(format!("mind-show-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(&repo).unwrap();
    let project = test_project(&repo);
    let conn = db::open(&project.db_path()).unwrap();
    db::insert(&conn, &plan("live", "in_progress")).unwrap();
    db::insert(&conn, &plan("queued", "pending")).unwrap();
    db::insert(&conn, &plan("finished", "done")).unwrap();
    db::insert(&conn, &plan("shipped", "done")).unwrap();
    project
}

#[test]
fn show_board_hides_done_and_counts_footer() {
    let project = project_with_plans("board");
    let out = tools::show_impl(&project, None, None, false).unwrap();
    assert!(out.contains("| live |"), "{out}");
    assert!(out.contains("| queued |"), "{out}");
    assert!(!out.contains("finished"), "{out}");
    assert!(!out.contains("shipped"), "{out}");
    assert!(out.contains("2 done hidden — use all=true"), "{out}");
}

#[test]
fn show_board_all_true_restores_done() {
    let project = project_with_plans("board-all");
    let out = tools::show_impl(&project, None, None, true).unwrap();
    assert!(out.contains("| finished |"), "{out}");
    assert!(out.contains("| shipped |"), "{out}");
    assert!(!out.contains("hidden"), "{out}");
}

#[test]
fn show_tree_hides_done_unless_all() {
    let project = project_with_plans("tree");
    let tree = tools::show_impl(&project, None, Some("tree".into()), false).unwrap();
    assert!(tree.contains("live"), "{tree}");
    assert!(tree.contains("queued"), "{tree}");
    assert!(!tree.contains("finished"), "{tree}");
    assert!(!tree.contains("shipped"), "{tree}");
    assert!(tree.contains("2 done hidden — use all=true"), "{tree}");

    let full = tools::show_impl(&project, None, Some("tree".into()), true).unwrap();
    assert!(full.contains("finished"), "{full}");
    assert!(!full.contains("hidden"), "{full}");
}

#[test]
fn show_named_detail_ignores_done_filter() {
    let project = project_with_plans("detail");
    let names = vec!["finished".to_string()];
    let out = tools::show_impl(&project, Some(names.as_slice()), None, false).unwrap();
    assert!(out.contains("# finished —"), "{out}");
    assert!(out.contains("- status: done"), "{out}");
    assert!(out.contains("## Goal"), "{out}");
    assert!(!out.contains("hidden"), "{out}");
}

#[test]
fn show_batch_renders_each_plan_in_order() {
    let project = project_with_plans("batch");
    let names = vec!["queued".to_string(), "finished".to_string()];
    let out = tools::show_impl(&project, Some(names.as_slice()), None, false).unwrap();
    let queued = out.find("# queued —").unwrap();
    let finished = out.find("# finished —").unwrap();
    assert!(queued < finished, "{out}");
    assert!(out.contains("- status: done"), "{out}");
    assert!(!out.contains("Unknown plans"), "{out}");
}

#[test]
fn show_batch_reports_unknown_and_keeps_known() {
    let project = project_with_plans("batch-unknown");
    let names = vec!["live".to_string(), "nope".to_string()];
    let out = tools::show_impl(&project, Some(names.as_slice()), None, false).unwrap();
    assert!(out.contains("# live —"), "{out}");
    assert!(out.ends_with("Unknown plans: nope"), "{out}");
}

#[test]
fn show_single_name_matches_direct_detail() {
    let project = project_with_plans("batch-single");
    let names = vec!["finished".to_string()];
    let out = tools::show_impl(&project, Some(names.as_slice()), None, false).unwrap();
    let d = tools::detail_impl(&project, "finished").unwrap();
    let expected = tools::render_detail(
        &d.plan,
        &d.depends_on,
        &d.dependents,
        &d.todos,
        &d.notes,
    );
    assert_eq!(out, expected);
}

#[test]
fn show_mermaid_stays_unfiltered() {
    let project = project_with_plans("mermaid");
    let conn = db::open(&project.db_path()).unwrap();
    db::set_deps(&conn, "queued", &["finished".to_string()]).unwrap();

    let no_all = tools::show_impl(&project, None, Some("mermaid".into()), false).unwrap();
    let with_all = tools::show_impl(&project, None, Some("mermaid".into()), true).unwrap();
    assert_eq!(no_all, with_all);
    assert!(no_all.contains("queued-->|depends on|finished"), "{no_all}");
    assert!(!no_all.contains("hidden"), "{no_all}");
}

// ---------- plans_search ----------

/// An empty registry project the test seeds itself.
fn search_project(tag: &str) -> state::Project {
    let repo = std::env::temp_dir().join(format!("mind-search-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(&repo).unwrap();
    test_project(&repo)
}

fn seed_plan(project: &state::Project, name: &str, status: &str, goal: &str) {
    let conn = db::open(&project.db_path()).unwrap();
    let mut p = plan(name, status);
    p.goal = goal.to_string();
    db::insert(&conn, &p).unwrap();
}

#[test]
fn search_finds_each_field() {
    let conn = memory_db();
    db::insert(&conn, &plan("needle-plan", "pending")).unwrap();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();
    db::update(
        &conn,
        "alpha",
        &Patch {
            title: Some("the needle in the title"),
            goal: Some("goal chasing the needle"),
            context: Some("context notes the needle too"),
            ..Default::default()
        },
    )
    .unwrap();
    db::todo_add(&conn, "alpha", "step that greps the needle").unwrap();
    db::note_add(&conn, "alpha", "a note about the needle").unwrap();

    let hits = db::search(&conn, "needle").unwrap();
    let found: Vec<(&str, &str)> = hits
        .iter()
        .map(|h| (h.plan.as_str(), h.field.as_str()))
        .collect();
    for (name, field) in [
        ("needle-plan", "name"),
        ("alpha", "title"),
        ("alpha", "goal"),
        ("alpha", "context"),
        ("alpha", "todo"),
        ("alpha", "note"),
    ] {
        assert!(found.contains(&(name, field)), "missing {name}/{field}: {found:?}");
    }
}

#[test]
fn search_is_case_insensitive_and_returns_the_line() {
    let conn = memory_db();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();
    db::update(
        &conn,
        "alpha",
        &Patch {
            goal: Some("Money flows uphill\nsecond line"),
            ..Default::default()
        },
    )
    .unwrap();

    let hits = db::search(&conn, "MONEY").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].field, "goal");
    // The matching line, not the whole field: the second line never shows.
    assert_eq!(hits[0].line, "Money flows uphill");
    assert_eq!(db::search(&conn, "money").unwrap().len(), 1);
}

#[test]
fn search_treats_wildcards_as_plain_text() {
    let conn = memory_db();
    db::insert(&conn, &plan("alpha", "pending")).unwrap();
    db::update(
        &conn,
        "alpha",
        &Patch {
            goal: Some("100% done"),
            ..Default::default()
        },
    )
    .unwrap();

    let hits = db::search(&conn, "%").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line, "100% done");
    // A SQL LIKE would read %% as "match everything".
    assert!(db::search(&conn, "%%").unwrap().is_empty());
}

#[test]
fn search_full_detail_up_to_ten_plans() {
    let project = search_project("full-ten");
    for i in 0..10 {
        seed_plan(&project, &format!("hit{i}"), "pending", "goal of money plan");
    }
    let out = tools::search_impl(&project, "money").unwrap();
    assert!(out.contains("# hit0 —"), "{out}");
    assert!(out.contains("# hit9 —"), "{out}");
    assert!(!out.contains("why:"), "{out}");
    assert!(!out.contains("plans match"), "{out}");
}

#[test]
fn search_compact_table_above_ten_plans() {
    let project = search_project("compact");
    for i in 0..10 {
        let name = format!("hit{i}");
        seed_plan(&project, &name, "pending", &format!("goal of {name} money"));
    }
    seed_plan(&project, "hit10", "done", "goal of hit10 money");

    let out = tools::search_impl(&project, "money").unwrap();
    assert!(out.contains("11 plans match 'money'"), "{out}");
    assert!(out.contains("| hit0 |"), "{out}");
    // Done work stays in the table, glyph and all.
    assert!(out.contains("| ✓ done |"), "{out}");
    assert!(out.contains("why:"), "{out}");
    assert!(out.contains("- hit3 (goal): goal of hit3 money"), "{out}");
    // Compact mode never renders full records.
    assert!(!out.contains("# hit0 —"), "{out}");
}

#[test]
fn search_includes_done_plans_with_full_record() {
    let project = search_project("done");
    {
        let conn = db::open(&project.db_path()).unwrap();
        db::insert(&conn, &plan("archive", "done")).unwrap();
        db::note_add(&conn, "archive", "landed via the money transfer fix").unwrap();
    }
    // The needle exists only in a done plan's note: one call, full record.
    let out = tools::search_impl(&project, "money").unwrap();
    assert!(out.contains("# archive —"), "{out}");
    assert!(out.contains("- status: done"), "{out}");
    assert!(out.contains("money transfer fix"), "{out}");
}

#[test]
fn search_no_hits_and_empty_query() {
    let project = search_project("empty");
    {
        let conn = db::open(&project.db_path()).unwrap();
        db::insert(&conn, &plan("alpha", "pending")).unwrap();
    }
    assert_eq!(
        tools::search_impl(&project, "missing-word").unwrap(),
        "(no hits for 'missing-word')"
    );
    assert_eq!(tools::search_impl(&project, "   ").unwrap(), "(no query given)");
}

// ---------- snapshots ----------

fn populated_db() -> rusqlite::Connection {
    let conn = memory_db();
    db::insert(&conn, &plan("base", "pending")).unwrap();
    db::insert(&conn, &plan("follower", "pending")).unwrap();
    db::update(
        &conn,
        "base",
        &Patch {
            status: Some("done"),
            merge_commit: Some("abc1234"),
            ..Default::default()
        },
    )
    .unwrap();
    db::update(
        &conn,
        "follower",
        &Patch {
            status: Some("in_progress"),
            ..Default::default()
        },
    )
    .unwrap();
    db::set_deps(&conn, "follower", &["base".to_string()]).unwrap();
    db::todo_add(&conn, "follower", "first step").unwrap();
    let second = db::todo_add(&conn, "follower", "second step").unwrap();
    db::todo_edit(
        &conn,
        second,
        &TodoPatch {
            status: Some("done"),
            ..Default::default()
        },
    )
    .unwrap();
    db::note_add(&conn, "follower", "a decision").unwrap();
    conn
}

#[test]
fn export_is_deterministic() {
    let conn = populated_db();
    let first = snapshot::to_yaml(&snapshot::export(&conn).unwrap()).unwrap();
    let second = snapshot::to_yaml(&snapshot::export(&conn).unwrap()).unwrap();
    assert_eq!(first, second);
}

#[test]
fn snapshot_roundtrip_is_lossless() {
    let source = populated_db();
    let yaml = snapshot::to_yaml(&snapshot::export(&source).unwrap()).unwrap();

    let target = memory_db();
    let snap: snapshot::Snapshot = serde_yaml::from_str(&yaml).unwrap();
    snapshot::import(&target, &snap, false).unwrap();

    let restored = snapshot::to_yaml(&snapshot::export(&target).unwrap()).unwrap();
    assert_eq!(yaml, restored);

    // Ids and timestamps survive, and new rows continue past them.
    let follower = db::get(&target, "follower").unwrap().unwrap();
    assert_eq!(follower.status, "in_progress");
    assert_eq!(db::deps_of(&target, "follower").unwrap(), vec!["base"]);
    assert_eq!(
        db::get(&target, "base").unwrap().unwrap().merge_commit,
        "abc1234"
    );
    let notes = db::notes_of(&target, "follower").unwrap();
    assert_eq!(notes.len(), 1);
    assert!(!notes[0].created_at.is_empty());
    let next_todo = db::todo_add(&target, "follower", "post-import step").unwrap();
    assert!(next_todo > 2, "sequence must continue past restored ids");
}

#[test]
fn import_refuses_nonempty_registry_without_force() {
    let source = memory_db();
    db::insert(&source, &plan("alpha", "pending")).unwrap();
    let yaml = snapshot::to_yaml(&snapshot::export(&source).unwrap()).unwrap();
    let snap: snapshot::Snapshot = serde_yaml::from_str(&yaml).unwrap();

    let target = memory_db();
    db::insert(&target, &plan("occupied", "pending")).unwrap();
    assert!(snapshot::import(&target, &snap, false).is_err());
    snapshot::import(&target, &snap, true).unwrap();
    assert!(db::get(&target, "occupied").unwrap().is_none());
    assert_eq!(db::list(&target, None).unwrap().len(), 1);
}

// ---------- pre-id table migration ----------

/// A registry in the pre-id shape: identity = name, ordering =
/// sort_order, no done_at. `db::open` must rebuild it in place and keep
/// every row, edge, todo, and note.
#[test]
fn migration_rebuilds_pre_id_table_and_keeps_everything() {
    let dir = std::env::temp_dir().join(format!("mind-migrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("plans.db");
    let old = rusqlite::Connection::open(&db_path).unwrap();
    old.execute_batch(
        "CREATE TABLE plans(
           name TEXT PRIMARY KEY, title TEXT NOT NULL, branch TEXT NOT NULL DEFAULT '',
           status TEXT NOT NULL, sort_order INTEGER NOT NULL DEFAULT 0,
           merge_commit TEXT NOT NULL DEFAULT '', goal TEXT NOT NULL DEFAULT '',
           context TEXT NOT NULL DEFAULT '', definition_of_done TEXT NOT NULL DEFAULT '',
           review_type TEXT NOT NULL DEFAULT 'deep',
           created_at TEXT NOT NULL DEFAULT (datetime('now')),
           updated_at TEXT NOT NULL DEFAULT (datetime('now')));
         CREATE TABLE plan_deps(
           plan TEXT NOT NULL REFERENCES plans(name) ON DELETE CASCADE,
           depends_on TEXT NOT NULL REFERENCES plans(name) ON DELETE CASCADE,
           PRIMARY KEY(plan, depends_on));
         CREATE TABLE plan_todos(
           id INTEGER PRIMARY KEY AUTOINCREMENT, plan TEXT NOT NULL REFERENCES plans(name),
           text TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending',
           sort_order INTEGER NOT NULL DEFAULT 0,
           created_at TEXT NOT NULL DEFAULT (datetime('now')),
           updated_at TEXT NOT NULL DEFAULT (datetime('now')));
         CREATE TABLE plan_notes(
           id INTEGER PRIMARY KEY AUTOINCREMENT, plan TEXT NOT NULL REFERENCES plans(name),
           text TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT (datetime('now')));
         INSERT INTO plans(name, title, branch, status, sort_order, goal)
           VALUES('first', 'First plan', 'feat/first', 'pending', 2, 'goal one');
         INSERT INTO plans(name, title, branch, status, sort_order, merge_commit)
           VALUES('second', 'Second plan', '', 'done', 1, 'abc1234');
         INSERT INTO plan_deps VALUES('first', 'second');
         INSERT INTO plan_todos(plan, text, sort_order) VALUES('first', 'a step', 1);
         INSERT INTO plan_notes(plan, text) VALUES('first', 'a note');",
    )
    .unwrap();
    drop(old);

    let conn = db::open(&db_path).unwrap();

    // The old column is gone, the new shape is in place.
    let mut stmt = conn.prepare("PRAGMA table_info(plans)").unwrap();
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(!cols.iter().any(|c| c == "sort_order"));
    assert!(cols.iter().any(|c| c == "id"));
    assert!(cols.iter().any(|c| c == "done_at"));

    // Rows survived with deterministic ids (created_at ties, so name
    // breaks them): first < second.
    let list = db::list(&conn, None).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].name, "first");
    assert_eq!(list[1].name, "second");
    assert!(list[0].id < list[1].id);
    assert!(list.iter().all(|p| p.done_at.is_empty()));
    assert_eq!(list[1].merge_commit, "abc1234");
    assert_eq!(list[0].goal, "goal one");

    // Graph, todos, and notes survived the rebuild.
    assert_eq!(db::deps_of(&conn, "first").unwrap(), vec!["second"]);
    assert_eq!(db::todos_of(&conn, "first").unwrap().len(), 1);
    assert_eq!(db::notes_of(&conn, "first").unwrap().len(), 1);

    // The registry keeps working: new rows continue past the migrated ids.
    db::insert(&conn, &plan("third", "pending")).unwrap();
    let third = db::get(&conn, "third").unwrap().unwrap();
    assert!(third.id > list[1].id);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- version 1 snapshot import ----------

#[test]
fn v1_snapshot_imports_with_ids_in_file_order() {
    // Hand-written v1 file: `order` fields, no id, no done_at.
    let v1 = "\
version: 1
plans:
  - name: old-base
    title: Old base
    branch: ''
    status: done
    order: 1
    merge_commit: abc1234
    goal: goal base
    context: ''
    definition_of_done: ''
    review_type: deep
    created_at: '2026-01-01 00:00:00'
    updated_at: '2026-01-02 00:00:00'
    todos: []
    notes: []
  - name: old-follower
    title: Old follower
    branch: feat/old-follower
    status: pending
    order: 2
    merge_commit: ''
    goal: ''
    context: ''
    definition_of_done: ''
    review_type: none
    created_at: '2026-01-01 00:00:00'
    updated_at: '2026-01-02 00:00:00'
    depends_on:
      - old-base
    todos:
      - id: 1
        text: a step
        status: pending
        order: 1
        created_at: '2026-01-01 00:00:00'
        updated_at: '2026-01-01 00:00:00'
    notes: []
";
    let snap = snapshot::from_yaml(v1).unwrap();
    assert_eq!(snap.version, snapshot::SNAPSHOT_VERSION);
    let target = memory_db();
    snapshot::import(&target, &snap, false).unwrap();

    let list = db::list(&target, None).unwrap();
    assert_eq!(list.len(), 2);
    // File order becomes id order; done_at stays empty (v1 has no dates).
    assert_eq!(list[0].name, "old-base");
    assert_eq!(list[0].id, 1);
    assert!(list[0].done_at.is_empty());
    assert_eq!(list[1].name, "old-follower");
    assert_eq!(list[1].id, 2);
    assert_eq!(db::deps_of(&target, "old-follower").unwrap(), vec!["old-base"]);
    assert_eq!(db::todos_of(&target, "old-follower").unwrap().len(), 1);

    // The restored registry exports as a clean v2 file: ids and done_at
    // in, plan order out.
    let yaml = snapshot::to_yaml(&snapshot::export(&target).unwrap()).unwrap();
    assert!(yaml.contains("version: 2"));
    assert!(yaml.contains("id: 1"));
    assert!(yaml.contains("done_at: ''"));
}
