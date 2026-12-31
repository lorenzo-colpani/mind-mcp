//! SQLite storage for the plan registry: plans, their dependency graph,
//! per-plan todos, and per-plan notes. The database file lives in the
//! repo's state dir (`~/.config/opencode/mind/<repo-slug>/plans.db`) and
//! is machine-local state; paths come from `state::Project`.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, params};

pub const STATUSES: [&str; 4] = ["pending", "in_progress", "partial", "done"];
pub const TODO_STATUSES: [&str; 3] = ["pending", "in_progress", "done"];
pub const REVIEW_TYPES: [&str; 3] = ["deep", "quick", "none"];

#[derive(Clone, Debug, serde::Serialize)]
pub struct Plan {
    /// Stable identity: assigned once, never reused. The name stays the
    /// mutation handle; the id is the short reference for humans and agents.
    pub id: i64,
    pub name: String,
    pub title: String,
    pub branch: String,
    pub status: String,
    /// Completion timestamp, set automatically on the done transition and
    /// cleared on reopen. Empty means never done — historical rows carry
    /// no date by design.
    pub done_at: String,
    pub merge_commit: String,
    pub goal: String,
    pub context: String,
    pub definition_of_done: String,
    pub review_type: String,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Todo {
    pub id: i64,
    pub plan: String,
    pub text: String,
    pub status: String,
    pub sort_order: i64,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Note {
    pub id: i64,
    pub plan: String,
    pub text: String,
    pub created_at: String,
}

pub const PLAN_COLS: &str = "id, name, title, branch, status, done_at, merge_commit, \
                             goal, context, definition_of_done, review_type";
const PLAN_COLS_NO_ID: &str = "name, title, branch, status, done_at, merge_commit, \
                               goal, context, definition_of_done, review_type";

const BASE_SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS plans(
   id INTEGER PRIMARY KEY AUTOINCREMENT,
   name TEXT NOT NULL UNIQUE,
   title TEXT NOT NULL,
   branch TEXT NOT NULL DEFAULT '',
   status TEXT NOT NULL CHECK(status IN ('pending','in_progress','partial','done')),
   done_at TEXT NOT NULL DEFAULT '',
   merge_commit TEXT NOT NULL DEFAULT '',
   goal TEXT NOT NULL DEFAULT '',
   context TEXT NOT NULL DEFAULT '',
   definition_of_done TEXT NOT NULL DEFAULT '',
   review_type TEXT NOT NULL DEFAULT 'deep' CHECK(review_type IN ('deep','quick','none')),
   created_at TEXT NOT NULL DEFAULT (datetime('now')),
   updated_at TEXT NOT NULL DEFAULT (datetime('now'))
 );
 CREATE TABLE IF NOT EXISTS plan_deps(
   plan TEXT NOT NULL REFERENCES plans(name) ON DELETE CASCADE,
   depends_on TEXT NOT NULL REFERENCES plans(name) ON DELETE CASCADE,
   PRIMARY KEY(plan, depends_on)
 );
 CREATE TABLE IF NOT EXISTS plan_todos(
   id INTEGER PRIMARY KEY AUTOINCREMENT,
   plan TEXT NOT NULL REFERENCES plans(name) ON DELETE CASCADE ON UPDATE CASCADE,
   text TEXT NOT NULL,
   status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','in_progress','done')),
   sort_order INTEGER NOT NULL DEFAULT 0,
   created_at TEXT NOT NULL DEFAULT (datetime('now')),
   updated_at TEXT NOT NULL DEFAULT (datetime('now'))
 );
 CREATE TABLE IF NOT EXISTS plan_notes(
   id INTEGER PRIMARY KEY AUTOINCREMENT,
   plan TEXT NOT NULL REFERENCES plans(name) ON DELETE CASCADE ON UPDATE CASCADE,
   text TEXT NOT NULL,
   created_at TEXT NOT NULL DEFAULT (datetime('now'))
 );";

pub fn open(path: &Path) -> anyhow::Result<Connection> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // Two agents may mutate the same shared registry at once.
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(BASE_SCHEMA)?;
    upgrade(&conn)?;
    Ok(conn)
}

/// Bring older databases up to the current shape. Idempotent; no-op on
/// fresh databases. Two processes may race past a check, so duplicate /
/// no-such-column errors are success, and the table rebuild re-checks
/// inside its write transaction.
fn upgrade(conn: &Connection) -> anyhow::Result<()> {
    let cols: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(plans)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    const ADD: [(&str, &str); 5] = [
        ("goal", "TEXT NOT NULL DEFAULT ''"),
        ("context", "TEXT NOT NULL DEFAULT ''"),
        ("definition_of_done", "TEXT NOT NULL DEFAULT ''"),
        (
            "review_type",
            "TEXT NOT NULL DEFAULT 'deep' CHECK(review_type IN ('deep','quick','none'))",
        ),
        ("done_at", "TEXT NOT NULL DEFAULT ''"),
    ];
    for (col, decl) in ADD {
        if cols.iter().any(|c| c == col) {
            continue;
        }
        if let Err(e) = conn.execute(&format!("ALTER TABLE plans ADD COLUMN {col} {decl}"), [])
            && !e.to_string().contains("duplicate column name")
        {
            return Err(e.into());
        }
    }
    if cols.iter().any(|c| c == "progress")
        && let Err(e) = conn.execute("ALTER TABLE plans DROP COLUMN progress", [])
        && !e.to_string().contains("no such column")
    {
        return Err(e.into());
    }
    if cols.iter().any(|c| c == "sort_order") || !cols.iter().any(|c| c == "id") {
        rebuild_plans_table(conn)?;
    }
    Ok(())
}

/// Replace the pre-id plans table (identity = name, ordering =
/// sort_order) with the current one (identity = id, no sort_order).
/// SQLite cannot ALTER a primary key in, so the rows move through a
/// fresh table. Ids are assigned deterministically: created_at, then
/// name. done_at stays empty — historical completions carry no date by
/// decision. The shape re-check sits inside the write transaction, so a
/// second process that already read the old shape skips instead of
/// dropping the rebuilt table.
fn rebuild_plans_table(conn: &Connection) -> anyhow::Result<()> {
    // Foreign keys must be off outside a transaction for the drop/rename
    // to pass; plan_deps references plans(name), and the name survives
    // the rebuild, so the reference stays valid.
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let run = || -> anyhow::Result<()> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let stale = table_has_column(conn, "sort_order")? || !table_has_column(conn, "id")?;
        if !stale {
            conn.execute_batch("COMMIT")?;
            return Ok(());
        }
        if let Err(e) = conn.execute_batch(REBUILD_SQL) {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e.into());
        }
        conn.execute_batch("COMMIT")?;
        Ok(())
    };
    let result = run();
    conn.pragma_update(None, "foreign_keys", "ON")?;
    result
}

const REBUILD_SQL: &str = "\
CREATE TABLE plans_new(
   id INTEGER PRIMARY KEY AUTOINCREMENT,
   name TEXT NOT NULL UNIQUE,
   title TEXT NOT NULL,
   branch TEXT NOT NULL DEFAULT '',
   status TEXT NOT NULL CHECK(status IN ('pending','in_progress','partial','done')),
   done_at TEXT NOT NULL DEFAULT '',
   merge_commit TEXT NOT NULL DEFAULT '',
   goal TEXT NOT NULL DEFAULT '',
   context TEXT NOT NULL DEFAULT '',
   definition_of_done TEXT NOT NULL DEFAULT '',
   review_type TEXT NOT NULL DEFAULT 'deep' CHECK(review_type IN ('deep','quick','none')),
   created_at TEXT NOT NULL DEFAULT (datetime('now')),
   updated_at TEXT NOT NULL DEFAULT (datetime('now'))
 );
 INSERT INTO plans_new(name, title, branch, status, done_at, merge_commit,
    goal, context, definition_of_done, review_type, created_at, updated_at)
 SELECT name, title, branch, status, '', merge_commit,
    goal, context, definition_of_done, review_type, created_at, updated_at
 FROM plans ORDER BY created_at, name, rowid;
 DROP TABLE plans;
 ALTER TABLE plans_new RENAME TO plans;";

fn table_has_column(conn: &Connection, column: &str) -> anyhow::Result<bool> {
    let mut stmt = conn.prepare("PRAGMA table_info(plans)")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    Ok(rows.filter_map(Result::ok).any(|c| c == column))
}

fn row_to_plan(row: &rusqlite::Row) -> rusqlite::Result<Plan> {
    Ok(Plan {
        id: row.get("id")?,
        name: row.get("name")?,
        title: row.get("title")?,
        branch: row.get("branch")?,
        status: row.get("status")?,
        done_at: row.get("done_at")?,
        merge_commit: row.get("merge_commit")?,
        goal: row.get("goal")?,
        context: row.get("context")?,
        definition_of_done: row.get("definition_of_done")?,
        review_type: row.get("review_type")?,
    })
}

pub fn list(conn: &Connection, status: Option<&str>) -> anyhow::Result<Vec<Plan>> {
    let sql = match status {
        Some(_) => format!("SELECT {PLAN_COLS} FROM plans WHERE status = ?1 ORDER BY id"),
        None => format!("SELECT {PLAN_COLS} FROM plans ORDER BY id"),
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = match status {
        Some(s) => stmt.query_map(params![s], row_to_plan),
        None => stmt.query_map([], row_to_plan),
    }?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn get(conn: &Connection, name: &str) -> anyhow::Result<Option<Plan>> {
    Ok(conn
        .query_row(
            &format!("SELECT {PLAN_COLS} FROM plans WHERE name = ?1"),
            params![name],
            row_to_plan,
        )
        .optional()?)
}

/// Direct dependencies (what this plan waits for). Ordered by the
/// dependency's id so snapshot bytes never depend on scan order.
pub fn deps_of(conn: &Connection, name: &str) -> anyhow::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT depends_on FROM plan_deps WHERE plan = ?1
         ORDER BY (SELECT id FROM plans WHERE name = depends_on), depends_on",
    )?;
    let rows = stmt.query_map(params![name], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Direct dependents (who waits for this plan).
pub fn dependents_of(conn: &Connection, name: &str) -> anyhow::Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT plan FROM plan_deps WHERE depends_on = ?1 ORDER BY plan")?;
    let rows = stmt.query_map(params![name], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn all_edges(conn: &Connection) -> anyhow::Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare("SELECT plan, depends_on FROM plan_deps ORDER BY plan")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn insert(conn: &Connection, p: &Plan) -> anyhow::Result<()> {
    if !crate::state::valid_name(&p.name) {
        bail!(
            "invalid name '{}': use lowercase letters, digits, hyphens",
            p.name
        );
    }
    if !STATUSES.contains(&p.status.as_str()) {
        bail!(
            "invalid status '{}' (allowed: {})",
            p.status,
            STATUSES.join(", ")
        );
    }
    if !REVIEW_TYPES.contains(&p.review_type.as_str()) {
        bail!(
            "invalid review_type '{}' (allowed: {})",
            p.review_type,
            REVIEW_TYPES.join(", ")
        );
    }
    // id > 0 restores an explicit id (snapshot import); normal adds leave
    // id at 0 and let AUTOINCREMENT assign the next one. AUTOINCREMENT
    // never reuses a freed id.
    if p.id > 0 {
        conn.execute(
            "INSERT INTO plans(id, name, title, branch, status, done_at, merge_commit,
                goal, context, definition_of_done, review_type)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                p.id,
                p.name,
                p.title,
                p.branch,
                p.status,
                p.done_at,
                p.merge_commit,
                p.goal,
                p.context,
                p.definition_of_done,
                p.review_type,
            ],
        )?;
    } else {
        conn.execute(
            &format!(
                "INSERT INTO plans({PLAN_COLS_NO_ID})
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
            ),
            params![
                p.name,
                p.title,
                p.branch,
                p.status,
                p.done_at,
                p.merge_commit,
                p.goal,
                p.context,
                p.definition_of_done,
                p.review_type,
            ],
        )?;
    }
    Ok(())
}

/// Update provided fields only. `depends_on` here means: replace the whole
/// list. `None` leaves it untouched. A status change to `done` stamps
/// `done_at`; any move off `done` clears it.
#[derive(Default)]
pub struct Patch<'a> {
    pub title: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub status: Option<&'a str>,
    pub merge_commit: Option<&'a str>,
    pub goal: Option<&'a str>,
    pub context: Option<&'a str>,
    pub definition_of_done: Option<&'a str>,
    pub review_type: Option<&'a str>,
}

pub fn update(conn: &Connection, name: &str, patch: &Patch) -> anyhow::Result<()> {
    let current = get(conn, name)?.ok_or_else(|| anyhow::anyhow!("unknown plan '{name}'"))?;
    if let Some(status) = patch.status
        && !STATUSES.contains(&status)
    {
        bail!(
            "invalid status '{status}' (allowed: {})",
            STATUSES.join(", ")
        );
    }
    if let Some(r) = patch.review_type
        && !REVIEW_TYPES.contains(&r)
    {
        bail!(
            "invalid review_type '{r}' (allowed: {})",
            REVIEW_TYPES.join(", ")
        );
    }

    let mut sets: Vec<&str> = vec!["updated_at = datetime('now')"];
    let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    macro_rules! push_str {
        ($col:expr, $val:expr) => {{
            sets.push(concat!($col, " = ?"));
            values.push(Box::new($val.to_string()));
        }};
    }
    if let Some(v) = patch.title {
        push_str!("title", v)
    }
    if let Some(v) = patch.branch {
        push_str!("branch", v)
    }
    if let Some(v) = patch.status {
        push_str!("status", v)
    }
    if let Some(v) = patch.merge_commit {
        push_str!("merge_commit", v)
    }
    if let Some(v) = patch.goal {
        push_str!("goal", v)
    }
    if let Some(v) = patch.context {
        push_str!("context", v)
    }
    if let Some(v) = patch.definition_of_done {
        push_str!("definition_of_done", v)
    }
    if let Some(v) = patch.review_type {
        push_str!("review_type", v)
    }
    if let Some(status) = patch.status {
        let now_done = status == "done";
        let was_done = current.status == "done";
        if now_done && !was_done {
            sets.push("done_at = datetime('now')");
        } else if !now_done && was_done {
            sets.push("done_at = ''");
        }
    }

    // Positional binding: sets[i] pairs with values[i].
    let sql = format!("UPDATE plans SET {} WHERE name = ?", sets.join(", "));
    values.push(Box::new(name.to_string()));
    let changed = conn.execute(
        &sql,
        rusqlite::params_from_iter(values.iter().map(|v| v.as_ref())),
    )?;
    anyhow::ensure!(changed == 1, "plan '{name}' vanished during update");
    Ok(())
}

pub fn delete(conn: &Connection, name: &str) -> anyhow::Result<()> {
    if get(conn, name)?.is_none() {
        bail!("unknown plan '{name}'");
    }
    let changed = conn.execute("DELETE FROM plans WHERE name = ?1", params![name])?;
    anyhow::ensure!(changed == 1, "plan '{name}' vanished during delete");
    Ok(())
}

/// Rename a plan and rewrite every edge that references it, both as a
/// dependency and as a dependent. Todos and notes follow through ON UPDATE
/// CASCADE. The graph shape never changes, so no cycle check runs.
pub fn rename(conn: &Connection, old: &str, new: &str) -> anyhow::Result<()> {
    if get(conn, old)?.is_none() {
        bail!("unknown plan '{old}'");
    }
    if !crate::state::valid_name(new) {
        bail!("invalid name '{new}': use lowercase letters, digits, hyphens");
    }
    if new == old {
        bail!("new name equals the current name");
    }
    if exists(conn, new)? {
        bail!("plan '{new}' already exists");
    }

    // plan_deps references plans(name) without ON UPDATE CASCADE. Defer FK
    // checks to COMMIT so the edge rewrites and the row rename land as one
    // atomic step.
    conn.pragma_update(None, "defer_foreign_keys", "ON")?;
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE plan_deps SET depends_on = ?1 WHERE depends_on = ?2",
        params![new, old],
    )?;
    tx.execute(
        "UPDATE plan_deps SET plan = ?1 WHERE plan = ?2",
        params![new, old],
    )?;
    tx.execute(
        "UPDATE plans SET name = ?1, updated_at = datetime('now') WHERE name = ?2",
        params![new, old],
    )?;
    tx.commit()?;
    Ok(())
}

fn exists(conn: &Connection, name: &str) -> anyhow::Result<bool> {
    Ok(get(conn, name)?.is_some())
}

/// Replace the whole dependency list of `plan`. Validates targets and rejects
/// cycles (a cycle is any path plan -> dep -> ... -> plan).
pub fn set_deps(conn: &Connection, plan: &str, deps: &[String]) -> anyhow::Result<()> {
    if !deps.iter().all(|d| d != plan) {
        bail!("plan cannot depend on itself");
    }
    for d in deps {
        if !exists(conn, d)? {
            bail!("unknown dependency plan '{d}'");
        }
    }

    // Cycle check over the proposed graph.
    let mut edges: Vec<(String, String)> = all_edges(conn)?
        .into_iter()
        .filter(|(p, _)| p != plan)
        .collect();
    edges.extend(deps.iter().map(|d| (plan.to_string(), d.clone())));

    let mut stack: Vec<&str> = deps.iter().map(String::as_str).collect();
    let mut seen: Vec<String> = Vec::new();
    while let Some(node) = stack.pop() {
        if node == plan {
            bail!("dependency cycle detected through '{plan}'");
        }
        if seen.iter().any(|s| s == node) {
            continue;
        }
        seen.push(node.to_string());
        for (p, d) in &edges {
            if p == node {
                stack.push(d.as_str());
            }
        }
    }

    conn.execute("DELETE FROM plan_deps WHERE plan = ?1", params![plan])?;
    for d in deps {
        conn.execute(
            "INSERT INTO plan_deps(plan, depends_on) VALUES(?1, ?2)",
            params![plan, d],
        )?;
    }
    Ok(())
}

/// Run `f` inside one BEGIN IMMEDIATE transaction. Multi-statement
/// mutations must use this: two agents (separate MCP servers, or CLI vs
/// MCP) share the plans.db file, and the process-local write lock
/// cannot serialize them.
pub fn with_immediate<T>(
    conn: &Connection,
    f: impl FnOnce(&Connection) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    match f(conn) {
        Ok(v) => {
            conn.execute_batch("COMMIT")?;
            Ok(v)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// Pending plans whose every dependency is `done`, ordered by id. Callers
/// rank by unlock score (`priority_sort`).
pub fn ready(conn: &Connection) -> anyhow::Result<Vec<Plan>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {PLAN_COLS} FROM plans p
             WHERE p.status = 'pending'
               AND NOT EXISTS (
                 SELECT 1 FROM plan_deps d JOIN plans q ON q.name = d.depends_on
                 WHERE d.plan = p.name AND q.status <> 'done')
             ORDER BY p.id"
    ))?;
    let rows = stmt.query_map([], row_to_plan)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

// ---------- graph priority ----------

/// Unlock score per open plan: the count of distinct not-done plans that
/// become reachable when this plan lands — direct dependents plus
/// everything they unlock in turn. Traversal never expands through a
/// done plan: its dependents are already unblocked, so the plan beneath
/// it opens no new work. Pure function of the dependency graph, so the
/// pick order stays deterministic.
pub fn unlock_scores(
    conn: &Connection,
) -> anyhow::Result<std::collections::HashMap<String, i64>> {
    let mut stmt = conn.prepare("SELECT name, status FROM plans")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut dependents: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for (plan_name, dep) in all_edges(conn)? {
        dependents.entry(dep).or_default().push(plan_name);
    }

    let mut scores = std::collections::HashMap::new();
    for (name, status) in &rows {
        if status == "done" {
            continue;
        }
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut stack: Vec<String> = dependents.get(name).cloned().unwrap_or_default();
        while let Some(node) = stack.pop() {
            if rows
                .iter()
                .any(|(n, s)| n == &node && s == "done")
            {
                continue;
            }
            if !visited.insert(node.clone()) {
                continue;
            }
            stack.extend(dependents.get(&node).cloned().unwrap_or_default());
        }
        scores.insert(name.clone(), visited.len() as i64);
    }
    Ok(scores)
}

/// Board/ready order, derived once and shared by every surface:
/// active work first (id asc), then pending by unlock score descending
/// with id as the tiebreak, done work last (id asc).
pub fn priority_sort(mut plans: Vec<Plan>, scores: &std::collections::HashMap<String, i64>) -> Vec<Plan> {
    fn rank(status: &str) -> u8 {
        match status {
            "pending" => 1,
            "done" => 2,
            _ => 0, // in_progress, partial
        }
    }
    let score = |p: &Plan| scores.get(&p.name).copied().unwrap_or(0);
    plans.sort_by(|a, b| {
        rank(&a.status)
            .cmp(&rank(&b.status))
            .then_with(|| match (rank(&a.status), rank(&b.status)) {
                (1, 1) => score(b).cmp(&score(a)).then_with(|| a.id.cmp(&b.id)),
                _ => a.id.cmp(&b.id),
            })
    });
    plans
}

// ---------- search ----------

/// One search result: the plan, the field kind that matched
/// (name, title, goal, context, note, todo), and the first matching line.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SearchHit {
    pub plan: String,
    pub field: String,
    pub line: String,
}

/// Case-insensitive substring search across plan fields (name, title,
/// goal, context) and every note and todo. Matching happens in Rust over
/// lowercased text: SQLite LIKE would read `%` and `_` in the query as
/// wildcards. One hit per plan and field; plans come back in run order.
pub fn search(conn: &Connection, query: &str) -> anyhow::Result<Vec<SearchHit>> {
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    // (id, plan name) rides along so the final sort is by creation order.
    let mut ranked: Vec<(i64, String, SearchHit)> = Vec::new();

    let mut stmt = conn.prepare(
        "SELECT name, id, title, goal, context FROM plans ORDER BY id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;
    for row in rows {
        let (name, id, title, goal, context) = row?;
        for (field, text) in [
            ("name", name.as_str()),
            ("title", title.as_str()),
            ("goal", goal.as_str()),
            ("context", context.as_str()),
        ] {
            if let Some(line) = matching_line(text, &needle) {
                ranked.push((
                    id,
                    name.clone(),
                    SearchHit {
                        plan: name.clone(),
                        field: field.into(),
                        line,
                    },
                ));
            }
        }
    }

    // Notes and todos join the plans table so hits follow id order too.
    for (sql, field) in [
        (
            "SELECT t.plan, p.id, t.text FROM plan_todos t
             JOIN plans p ON p.name = t.plan
             ORDER BY p.id, t.plan, t.sort_order, t.id",
            "todo",
        ),
        (
            "SELECT n.plan, p.id, n.text FROM plan_notes n
             JOIN plans p ON p.name = n.plan
             ORDER BY p.id, n.plan, n.id",
            "note",
        ),
    ] {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (plan, id, text) = row?;
            if let Some(line) = matching_line(&text, &needle) {
                ranked.push((
                    id,
                    plan.clone(),
                    SearchHit {
                        plan,
                        field: field.into(),
                        line,
                    },
                ));
            }
        }
    }

    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(ranked.into_iter().map(|(_, _, hit)| hit).collect())
}

/// First line of `text` containing `needle`, both compared lowercased.
fn matching_line(text: &str, needle: &str) -> Option<String> {
    text.lines()
        .find(|line| line.to_lowercase().contains(needle))
        .map(str::to_string)
}

// ---------- todos ----------

pub fn todo_add(conn: &Connection, plan: &str, text: &str) -> anyhow::Result<i64> {
    if get(conn, plan)?.is_none() {
        bail!("unknown plan '{plan}'");
    }
    let order: i64 = conn.query_row(
        "SELECT COALESCE(MAX(sort_order), 0) + 1 FROM plan_todos WHERE plan = ?1",
        params![plan],
        |r| r.get(0),
    )?;
    conn.execute(
        "INSERT INTO plan_todos(plan, text, sort_order) VALUES(?1, ?2, ?3)",
        params![plan, text, order],
    )?;
    Ok(conn.last_insert_rowid())
}

#[derive(Default)]
pub struct TodoPatch<'a> {
    pub text: Option<&'a str>,
    pub status: Option<&'a str>,
    pub order: Option<i64>,
}

pub fn todo_edit(conn: &Connection, id: i64, patch: &TodoPatch) -> anyhow::Result<()> {
    if !todo_exists(conn, id)? {
        bail!("unknown todo id {id}");
    }
    if let Some(status) = patch.status
        && !TODO_STATUSES.contains(&status)
    {
        bail!(
            "invalid todo status '{status}' (allowed: {})",
            TODO_STATUSES.join(", ")
        );
    }

    let mut sets: Vec<&str> = vec!["updated_at = datetime('now')"];
    let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(t) = patch.text {
        sets.push("text = ?");
        values.push(Box::new(t.to_string()));
    }
    if let Some(s) = patch.status {
        sets.push("status = ?");
        values.push(Box::new(s.to_string()));
    }
    if let Some(o) = patch.order {
        sets.push("sort_order = ?");
        values.push(Box::new(o));
    }
    let sql = format!("UPDATE plan_todos SET {} WHERE id = ?", sets.join(", "));
    values.push(Box::new(id));
    let changed = conn.execute(
        &sql,
        rusqlite::params_from_iter(values.iter().map(|v| v.as_ref())),
    )?;
    anyhow::ensure!(changed == 1, "todo {id} vanished during edit");
    Ok(())
}

pub fn todo_remove(conn: &Connection, id: i64) -> anyhow::Result<()> {
    if !todo_exists(conn, id)? {
        bail!("unknown todo id {id}");
    }
    let changed = conn.execute("DELETE FROM plan_todos WHERE id = ?1", params![id])?;
    anyhow::ensure!(changed == 1, "todo {id} vanished during remove");
    Ok(())
}

fn todo_exists(conn: &Connection, id: i64) -> anyhow::Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT id FROM plan_todos WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn row_to_todo(row: &rusqlite::Row) -> rusqlite::Result<Todo> {
    Ok(Todo {
        id: row.get("id")?,
        plan: row.get("plan")?,
        text: row.get("text")?,
        status: row.get("status")?,
        sort_order: row.get("sort_order")?,
    })
}

const TODO_COLS: &str = "id, plan, text, status, sort_order";

pub fn todos_of(conn: &Connection, plan: &str) -> anyhow::Result<Vec<Todo>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {TODO_COLS} FROM plan_todos WHERE plan = ?1 ORDER BY sort_order, id"
    ))?;
    let rows = stmt.query_map(params![plan], row_to_todo)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

// ---------- notes ----------

pub fn note_add(conn: &Connection, plan: &str, text: &str) -> anyhow::Result<i64> {
    if get(conn, plan)?.is_none() {
        bail!("unknown plan '{plan}'");
    }
    conn.execute(
        "INSERT INTO plan_notes(plan, text) VALUES(?1, ?2)",
        params![plan, text],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Owner plan of a note row; names the reason when the id is unknown.
fn note_plan(conn: &Connection, id: i64) -> anyhow::Result<String> {
    conn.query_row(
        "SELECT plan FROM plan_notes WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )
    .map_err(|err| match err {
        rusqlite::Error::QueryReturnedNoRows => anyhow::anyhow!("unknown note id {id}"),
        other => other.into(),
    })
}

/// Refuses when `id` is unknown or lives under a different plan.
fn note_guard(conn: &Connection, plan: &str, id: i64) -> anyhow::Result<()> {
    let owner = note_plan(conn, id)?;
    anyhow::ensure!(
        owner == plan,
        "note {id} belongs to plan '{owner}', not '{plan}'"
    );
    Ok(())
}

/// Rewrites a note's text in place; `created_at` is kept.
pub fn note_edit(conn: &Connection, plan: &str, id: i64, text: &str) -> anyhow::Result<()> {
    note_guard(conn, plan, id)?;
    let changed = conn.execute(
        "UPDATE plan_notes SET text = ?1 WHERE id = ?2",
        params![text, id],
    )?;
    anyhow::ensure!(changed == 1, "note {id} vanished during edit");
    Ok(())
}

/// Deletes the note row.
pub fn note_remove(conn: &Connection, plan: &str, id: i64) -> anyhow::Result<()> {
    note_guard(conn, plan, id)?;
    let changed = conn.execute("DELETE FROM plan_notes WHERE id = ?1", params![id])?;
    anyhow::ensure!(changed == 1, "note {id} vanished during remove");
    Ok(())
}

pub fn notes_of(conn: &Connection, plan: &str) -> anyhow::Result<Vec<Note>> {
    let mut stmt = conn
        .prepare("SELECT id, plan, text, created_at FROM plan_notes WHERE plan = ?1 ORDER BY id")?;
    let rows = stmt.query_map(params![plan], |row| {
        Ok(Note {
            id: row.get("id")?,
            plan: row.get("plan")?,
            text: row.get("text")?,
            created_at: row.get("created_at")?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}
