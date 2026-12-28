//! Shared plan logic: rendering, detail assembly, and the show/search/
//! todo/ready implementations. The CLI (`src/bin/mind.rs`) calls these
//! directly; the registry is the shared `plans.db`, nothing is generated
//! or synced.

use std::fmt::Write as _;

use serde::Serialize;

use crate::db::{self, Plan};
use crate::state::Project;

// ---------- rendering helpers ----------

/// Status glyph, shared by the CLI and the search hit table: done marks
/// finished work, filled/half/empty circles mark in-progress, partial,
/// and pending.
pub fn glyphs(status: &str) -> &'static str {
    match status {
        "done" => "\u{2713}",        // check
        "in_progress" => "\u{25cf}", // filled circle
        "partial" => "\u{25d0}",     // half circle
        _ => "\u{25cb}",             // empty circle
    }
}

/// Markdown board. `scores` drives the Unlocks column; done rows show
/// their completion date there instead — they unlock nothing.
fn render_board(
    plans: &[db::Plan],
    deps: &[(String, String)],
    scores: &std::collections::HashMap<String, i64>,
) -> String {
    let mut out = String::from(
        "| Id | Name | Status | Unlocks | Depends on | Goal |\n|---|---|---|---|---|---|\n",
    );
    for p in plans {
        let dep_list: Vec<&str> = deps
            .iter()
            .filter(|(a, _)| a == &p.name)
            .map(|(_, b)| b.as_str())
            .collect();
        let unlocks = match p.status.as_str() {
            "done" if p.done_at.is_empty() => "done".to_string(),
            "done" => p.done_at.clone(),
            _ => scores.get(&p.name).copied().unwrap_or(0).to_string(),
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} |",
            p.id,
            p.name,
            p.status,
            unlocks,
            if dep_list.is_empty() {
                "—".into()
            } else {
                dep_list.join(", ")
            },
            p.title
        );
    }
    out
}

/// Board-style table for search hits. Same columns as the board, but the
/// status column carries the glyph so done work stands out.
fn render_hit_table(plans: &[db::Plan], deps: &[(String, String)]) -> String {
    let mut out = String::from(
        "| Name | Status | Id | Depends on | Goal |\n|---|---|---|---|---|\n",
    );
    for p in plans {
        let dep_list: Vec<&str> = deps
            .iter()
            .filter(|(a, _)| a == &p.name)
            .map(|(_, b)| b.as_str())
            .collect();
        let _ = writeln!(
            out,
            "| {} | {} {} | {} | {} | {} |",
            p.name,
            glyphs(&p.status),
            p.status,
            p.id,
            if dep_list.is_empty() {
                "—".into()
            } else {
                dep_list.join(", ")
            },
            p.title
        );
    }
    out
}

/// Depth-first tree over `dependent` edges. Roots: plans with no dependencies.
/// Each plan prints once, under its first parent.
fn render_tree(plans: &[Plan], edges: &[(String, String)]) -> String {
    let children: Vec<(String, Vec<String>)> = plans
        .iter()
        .map(|p| {
            let kids: Vec<String> = edges
                .iter()
                .filter(|(a, _)| a == &p.name)
                .map(|(_, b)| b.clone())
                .collect();
            (p.name.clone(), kids)
        })
        .collect();

    let mut printed: Vec<String> = Vec::new();
    let mut out = String::new();

    fn walk(
        name: &str,
        depth: usize,
        children: &[(String, Vec<String>)],
        printed: &mut Vec<String>,
        out: &mut String,
    ) {
        if printed.iter().any(|p| p == name) {
            return;
        }
        printed.push(name.to_string());
        let _ = writeln!(out, "{}{}", "  ".repeat(depth), name);
        // Dependents of `name`, in board order.
        let dependents: Vec<&String> = children
            .iter()
            .filter(|(_, kids)| kids.iter().any(|k| k == name))
            .map(|(parent, _)| parent)
            .collect();
        for d in dependents {
            walk(d, depth + 1, children, printed, out);
        }
    }

    for (name, kids) in &children {
        if kids.is_empty() {
            walk(name, 0, &children, &mut printed, &mut out);
        }
    }
    // Plans inside a cycle never print above; flush them.
    for (name, _) in &children {
        if !printed.iter().any(|p| p == name) {
            walk(name, 0, &children, &mut printed, &mut out);
        }
    }
    out
}

fn render_mermaid(edges: &[(String, String)]) -> String {
    if edges.is_empty() {
        return "(no dependencies)\n".to_string();
    }
    let mut out = String::from("graph TD\n");
    for (plan, dep) in edges {
        let _ = writeln!(out, "  {plan}-->|depends on|{dep}");
    }
    out
}

/// One plan in full: record fields, then Goal / Context / Definition of done
/// / Steps / Notes sections. Empty sections are omitted.
pub fn render_detail(
    p: &Plan,
    deps: &[String],
    dependents: &[String],
    todos: &[db::Todo],
    notes: &[db::Note],
) -> String {
    let fmt_list = |items: &[String]| {
        if items.is_empty() {
            "—".to_string()
        } else {
            items.join(", ")
        }
    };
    let mut out = format!("# {} — {}\n\n", p.name, p.title);
    let _ = write!(out, "- id: {}\n- status: {}\n- review: {}\n", p.id, p.status, p.review_type);
    if !p.branch.is_empty() {
        let _ = writeln!(out, "- branch: {}", p.branch);
    }
    if !p.done_at.is_empty() {
        let _ = writeln!(out, "- done: {}", p.done_at);
    }
    if !p.merge_commit.is_empty() {
        let _ = writeln!(out, "- merge_commit: {}", p.merge_commit);
    }
    let _ = write!(
        out,
        "- depends on: {}\n- blocks: {}\n",
        fmt_list(deps),
        fmt_list(dependents)
    );

    let mut sect = |title: &str, body: &str| {
        if !body.trim().is_empty() {
            let _ = write!(out, "\n## {title}\n\n{}\n", body.trim());
        }
    };
    sect("Goal", &p.goal);
    sect("Context", &p.context);
    sect("Definition of done", &p.definition_of_done);

    if !todos.is_empty() {
        out.push_str("\n## Steps\n\n");
        for t in todos {
            match t.status.as_str() {
                "done" => {
                    let _ = writeln!(out, "- [x] {} (id {})", t.text, t.id);
                }
                "in_progress" => {
                    let _ = writeln!(out, "- [ ] {} (id {}, in_progress)", t.text, t.id);
                }
                _ => {
                    let _ = writeln!(out, "- [ ] {} (id {})", t.text, t.id);
                }
            }
        }
    }

    if !notes.is_empty() {
        out.push_str("\n## Notes\n\n");
        for n in notes {
            let _ = writeln!(out, "- {} (id {})", n.text.replace('\n', "\n  "), n.id);
        }
    }
    out
}

// ---------- shared logic (used by both the CLI and MCP handlers) ----------

/// A plan in structured form: record, dependency edges, todos, notes.
/// `show_impl` renders it; the CLI serializes it for `--json`.
#[derive(Serialize)]
pub struct PlanDetail {
    pub plan: Plan,
    pub depends_on: Vec<String>,
    pub dependents: Vec<String>,
    pub todos: Vec<db::Todo>,
    pub notes: Vec<db::Note>,
}

pub fn detail_opt(project: &Project, name: &str) -> anyhow::Result<Option<PlanDetail>> {
    let conn = project.open_registry()?;
    let Some(plan) = db::get(&conn, name)? else {
        return Ok(None);
    };
    Ok(Some(PlanDetail {
        depends_on: db::deps_of(&conn, name)?,
        dependents: db::dependents_of(&conn, name)?,
        todos: db::todos_of(&conn, name)?,
        notes: db::notes_of(&conn, name)?,
        plan,
    }))
}

pub fn detail_impl(project: &Project, name: &str) -> anyhow::Result<PlanDetail> {
    detail_opt(project, name)?.ok_or_else(|| anyhow::anyhow!("unknown plan '{name}'"))
}

/// Batch renderer: each known name in full, in order, records separated by
/// a blank line. Returns the output and the names missing from the registry
/// — callers report those without dropping the known plans.
pub fn render_details(
    project: &Project,
    names: &[String],
) -> anyhow::Result<(String, Vec<String>)> {
    let mut parts = Vec::new();
    let mut unknown = Vec::new();
    for name in names {
        match detail_opt(project, name)? {
            Some(d) => parts.push(render_detail(
                &d.plan,
                &d.depends_on,
                &d.dependents,
                &d.todos,
                &d.notes,
            )),
            None => unknown.push(name.clone()),
        }
    }
    Ok((parts.join("\n"), unknown))
}

pub fn show_impl(
    project: &Project,
    names: Option<&[String]>,
    format: Option<String>,
    all: bool,
) -> anyhow::Result<String> {
    if let Some(names) = names {
        if names.is_empty() {
            return Ok("(no names given)".to_string());
        }
        let (mut out, unknown) = render_details(project, names)?;
        if !unknown.is_empty() {
            let _ = write!(out, "\nUnknown plans: {}", unknown.join(", "));
        }
        return Ok(out);
    }

    let conn = project.open_registry()?;
    let mut plans = db::list(&conn, None)?;
    let mut footer = String::new();
    if !all {
        let total = plans.len();
        plans.retain(|p| p.status != "done");
        let hidden = total - plans.len();
        if hidden > 0 {
            footer = format!("\n{hidden} done hidden — use all=true");
        }
    }
    let edges = db::all_edges(&conn)?;
    match format.as_deref().unwrap_or("board") {
        "tree" => Ok(render_tree(&plans, &edges) + &footer),
        // Mermaid renders the full edge graph; no filter, no footer.
        "mermaid" => Ok(render_mermaid(&edges)),
        _ => {
            let scores = db::unlock_scores(&conn)?;
            Ok(render_board(&db::priority_sort(plans, &scores), &edges, &scores) + &footer)
        }
    }
}

/// Above this many distinct matching plans, search drops to the compact
/// hit table instead of full detail records.
const SEARCH_FULL_DETAIL_LIMIT: usize = 10;

/// Case-insensitive substring search across names, titles, goals,
/// context, notes, and todos. Done plans always match. Up to the limit:
/// the full detail record per hit, via the batch renderer. Past it: a
/// compact hit table plus one why: line per hit naming the plan, the
/// matched field, and the matching line.
pub fn search_impl(project: &Project, query: &str) -> anyhow::Result<String> {
    if query.trim().is_empty() {
        return Ok("(no query given)".to_string());
    }
    let hits = {
        let conn = project.open_registry()?;
        db::search(&conn, query)?
    };
    if hits.is_empty() {
        return Ok(format!("(no hits for '{query}')"));
    }

    // Distinct matching plans, in run order.
    let mut names: Vec<String> = Vec::new();
    for hit in &hits {
        if !names.contains(&hit.plan) {
            names.push(hit.plan.clone());
        }
    }

    if names.len() <= SEARCH_FULL_DETAIL_LIMIT {
        let (out, unknown) = render_details(project, &names)?;
        // Hits come from this registry; a concurrent delete between the
        // two reads is the only way a name goes missing here.
        if !unknown.is_empty() {
            let vanished = unknown.join(", ");
            return Ok(format!("{out}\nVanished during search: {vanished}"));
        }
        return Ok(out);
    }

    let conn = project.open_registry()?;
    let mut plans = db::list(&conn, None)?;
    plans.retain(|p| names.contains(&p.name));
    let mut out = format!(
        "{} plans match '{}' — hit table below; show a plan by name for full detail\n\n",
        names.len(),
        query
    );
    out.push_str(&render_hit_table(&plans, &db::all_edges(&conn)?));
    out.push_str("\nwhy:\n");
    for hit in &hits {
        let _ = writeln!(out, "- {} ({}): {}", hit.plan, hit.field, hit.line);
    }
    Ok(out)
}

/// Statuses a todo listing shows, in display order. Default: open work.
/// `all` adds done. An explicit status filter replaces the default set.
/// Unknown statuses yield an empty list; callers validate first.
pub fn visible_sections(status: Option<&str>, all: bool) -> Vec<&'static str> {
    const ORDER: [&str; 3] = ["in_progress", "pending", "done"];
    match status {
        Some(s) => ORDER.iter().copied().filter(|t| *t == s).collect(),
        None if all => ORDER.to_vec(),
        None => ORDER[..2].to_vec(),
    }
}

pub fn todo_list_impl(
    project: &Project,
    plan: &str,
    status: Option<String>,
    all: bool,
) -> anyhow::Result<String> {
    let conn = project.open_registry()?;
    if db::get(&conn, plan)?.is_none() {
        anyhow::bail!("unknown plan '{plan}'");
    }
    let todos = db::todos_of(&conn, plan)?;
    Ok(render_todo_list(plan, &todos, status.as_deref(), all))
}

/// Todos grouped by status — in_progress, pending, done (done only when
/// visible). An explicit filter always answers, even when empty.
pub fn render_todo_list(plan: &str, todos: &[db::Todo], status: Option<&str>, all: bool) -> String {
    let sections = visible_sections(status, all);
    let count = |s: &str| todos.iter().filter(|t| t.status == s).count();
    let label = |s: &str| match s {
        "in_progress" => "In progress",
        "pending" => "Pending",
        _ => "Done",
    };

    let mut out = String::new();
    for (i, s) in sections.iter().enumerate() {
        let group: Vec<&db::Todo> = todos.iter().filter(|t| t.status == *s).collect();
        if group.is_empty() {
            if status.is_some() {
                let _ = writeln!(out, "(no {s} todos)");
            }
            continue;
        }
        if i > 0 {
            out.push('\n');
        }
        let _ = writeln!(out, "## {}\n", label(s));
        for t in group {
            let _ = writeln!(out, "- {} (id {})", t.text, t.id);
        }
    }

    if out.is_empty() {
        return match count("done") {
            0 => format!("(no todos in '{plan}')"),
            done => format!("(no open todos in '{plan}' — {done} done; use --all)"),
        };
    }
    if !sections.contains(&"done") && count("done") > 0 {
        let _ = writeln!(
            out,
            "\n{} done hidden; use --all to show them",
            count("done")
        );
    }
    out.trim_end().to_string()
}

pub fn ready_impl(project: &Project) -> anyhow::Result<String> {
    let conn = project.open_registry()?;
    let scores = db::unlock_scores(&conn)?;
    let ready = db::priority_sort(db::ready(&conn)?, &scores);
    if ready.is_empty() {
        return Ok("Nothing is unblocked right now.".to_string());
    }
    Ok(render_board(&ready, &db::all_edges(&conn)?, &scores))
}

