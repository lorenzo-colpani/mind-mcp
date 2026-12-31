//! Human-facing CLI over the mind registry: browse plans, the dependency
//! tree, and mutate entries. One binary, one surface; the registry is the
//! shared plans.db.

use clap::{Parser, Subcommand};
use mind_mcp::{adopt, db, snapshot, state::Project, tools};

#[derive(Parser)]
#[command(name = "mind", about = "Plan registry CLI for humans")]
struct Cli {
    /// Emit machine-readable JSON where supported.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Plans in board order: active work first, pending by unlock score,
    /// done work hidden unless --all. `--after-id` keeps only plans with
    /// a higher id — "everything after plan X".
    Board {
        /// Only plans with this status.
        #[arg(long)]
        status: Option<String>,
        /// Include finished work.
        #[arg(long)]
        all: bool,
        /// Only plans whose stable id is greater than this.
        #[arg(long = "after-id")]
        after_id: Option<i64>,
    },
    /// Dependency graph. Without a plan: the active work, skipping edges
    /// between finished plans. With a plan: its direct dependencies and
    /// dependents, whatever their status.
    Tree {
        /// Focus on one plan (one hop each direction).
        plan: Option<String>,
        #[arg(long, default_value = "mermaid")]
        format: String,
        /// Include finished work.
        #[arg(long)]
        all: bool,
    },
    /// Plans in full: goal, context, definition of done, todos, notes.
    /// Unknown names fail the command and list every miss.
    Show { names: Vec<String> },
    /// Substring search across plans, notes, and todos, case-insensitive.
    /// Up to 10 matching plans: full detail per hit. More: compact hit
    /// table plus one why: line per hit.
    Search { query: String },
    /// Pending plans whose every dependency is done, gateway plans
    /// first: highest unlock score, lowest id on ties. `--after-id`
    /// keeps only plans with a higher id.
    Ready {
        /// Only plans whose stable id is greater than this.
        #[arg(long = "after-id")]
        after_id: Option<i64>,
    },
    Add {
        name: String,
        title: String,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        context: Option<String>,
        #[arg(long = "definition-of-done")]
        definition_of_done: Option<String>,
        #[arg(long = "review", default_value = "deep")]
        review_type: String,
        #[arg(long, default_value = "pending")]
        status: String,
        #[arg(long = "depends-on")]
        depends_on: Vec<String>,
    },
    Update {
        name: String,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        merge_commit: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        context: Option<String>,
        #[arg(long = "definition-of-done")]
        definition_of_done: Option<String>,
        #[arg(long = "review")]
        review_type: Option<String>,
        /// Clears the whole dependency list.
        #[arg(long = "clear-deps")]
        clear_deps: bool,
        #[arg(long = "depends-on")]
        depends_on: Vec<String>,
    },
    /// Renames a plan; dependency edges, todos, and notes follow.
    Rename { name: String, new_name: String },
    /// Deletes a plan and its dependency links, todos, and notes.
    Remove { name: String },
    /// Per-plan steps.
    Todo {
        #[command(subcommand)]
        cmd: TodoCmd,
    },
    /// Per-plan notes: append, edit in place, remove.
    Note {
        #[command(subcommand)]
        cmd: NoteCmd,
    },
    /// Portable YAML snapshot of the whole registry. Deterministic: the
    /// same state always produces the same bytes.
    Export {
        /// Target file, relative to the current directory.
        #[arg(default_value = "plans-export.yaml")]
        path: String,
    },
    /// Restore a snapshot. Refuses a non-empty registry without --force.
    Import {
        path: String,
        #[arg(long)]
        force: bool,
    },
    /// One-time migration into the repo registry: legacy hidden DB,
    /// plans/ folders, plans.md, plans.yaml.
    Adopt,
}

#[derive(Subcommand)]
enum TodoCmd {
    /// Todos by status: open work by default, done with --all.
    List {
        plan: String,
        /// Only todos with this status: pending, in_progress, or done.
        #[arg(long)]
        status: Option<String>,
        /// Include done todos.
        #[arg(long)]
        all: bool,
    },
    Add {
        plan: String,
        text: String,
    },
    Edit {
        id: i64,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        order: Option<i64>,
    },
    Remove {
        id: i64,
    },
}

#[derive(Subcommand)]
enum NoteCmd {
    /// Appends a note to a plan's log.
    Add { plan: String, text: String },
    /// Rewrites a note in place; created_at is kept.
    Edit {
        plan: String,
        id: i64,
        /// Replacement text.
        #[arg(long)]
        text: String,
    },
    /// Deletes the note row.
    Remove { plan: String, id: i64 },
}

fn open_project() -> anyhow::Result<(Project, rusqlite::Connection)> {
    let project = Project::resolve()?;
    if project.prepare()? {
        eprintln!(
            "migrated legacy plans.db into {}",
            project.db_path().display()
        );
    }
    let conn = db::open(&project.db_path())?;
    Ok((project, conn))
}

fn main() {
    // Piping into head/less closes stdout early; swallow exactly that panic
    // and keep the loud hook for every other failure.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let broken = info
            .payload()
            .downcast_ref::<String>()
            .is_some_and(|message| message.contains("Broken pipe"))
            || info
                .payload()
                .downcast_ref::<&str>()
                .is_some_and(|message| message.contains("Broken pipe"));
        if !broken {
            default_hook(info);
        }
    }));
    match std::panic::catch_unwind(real_main) {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            eprintln!("Error: {err:?}");
            std::process::exit(1);
        }
        Err(_) => std::process::exit(1),
    }
}

fn real_main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Adopt must run before anything opens (and thereby creates) plans.db.
    if let Cmd::Adopt = &cli.cmd {
        let project = Project::resolve()?;
        println!("{}", adopt::run(&project, &adopt::default_legacy_dir())?);
        return Ok(());
    }

    let (project, conn) = open_project()?;

    match &cli.cmd {
        Cmd::Board {
            status,
            all,
            after_id,
        } => {
            let mut plans = db::list(&conn, status.as_deref())?;
            if let Some(min) = after_id {
                plans.retain(|p| p.id > *min);
            }
            if status.is_none() && !*all {
                let total = plans.len();
                plans.retain(|p| p.status != "done");
                let hidden = total - plans.len();
                if hidden > 0 {
                    println!("{hidden} done plans hidden; use --all to show them\n");
                }
            }
            let scores = db::unlock_scores(&conn)?;
            let plans = db::priority_sort(plans, &scores);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&plans)?);
                return Ok(());
            }
            println!(
                "{:<6} {:<24} {:<12} {:<10} {:<22} TITLE",
                "#", "NAME", "STATUS", "UNLOCKS", "DEPENDS ON"
            );
            for p in &plans {
                let deps = db::deps_of(&conn, &p.name)?.join(",");
                let deps = if deps.len() > 20 {
                    format!("{}...", &deps[..20])
                } else {
                    deps
                };
                let unlocks = match p.status.as_str() {
                    "done" if p.done_at.is_empty() => "done".to_string(),
                    "done" => p.done_at.clone(),
                    _ => scores.get(&p.name).copied().unwrap_or(0).to_string(),
                };
                println!(
                    "{:<6} {} {:<24} {:<10} {:<22} {}",
                    p.id,
                    tools::glyphs(&p.status),
                    p.name,
                    unlocks,
                    deps,
                    p.title
                );
            }
            let done = plans.iter().filter(|p| p.status == "done").count();
            println!(
                "\n{} plans: {} done, {} active, {} pending",
                plans.len(),
                done,
                plans
                    .iter()
                    .filter(|p| p.status != "done" && p.status != "pending")
                    .count(),
                plans.iter().filter(|p| p.status == "pending").count(),
            );
        }

        Cmd::Tree { plan, format, all } => {
            let plans = db::list(&conn, None)?;
            let glyph_of = |name: &str| -> String {
                match plans.iter().find(|p| p.name == name) {
                    Some(p) => tools::glyphs(&p.status).to_string(),
                    None => String::new(),
                }
            };

            let mut edges: Vec<(String, String)> = db::all_edges(&conn)?
                .into_iter()
                .filter(|(plan_name, dep)| {
                    if *all {
                        return true;
                    }
                    match plan.as_deref() {
                        // Focused mode keeps every edge touching the plan.
                        Some(focus) => plan_name == focus || dep == focus,
                        // Whole-graph mode drops finished-to-finished edges.
                        None => {
                            let done = |n: &str| glyph_of(n) == "\u{2713}";
                            !(done(plan_name) && done(dep))
                        }
                    }
                })
                .collect();
            if let Some(focus) = plan.as_deref() {
                if db::get(&conn, focus)?.is_none() {
                    anyhow::bail!("unknown plan '{focus}'");
                }
                edges.retain(|(plan_name, dep)| plan_name == focus || dep == focus);
            }

            if format == "ascii" {
                for (dependent, dep) in &edges {
                    println!(
                        "{} {} --> {} {}",
                        glyph_of(dep),
                        dep,
                        glyph_of(dependent),
                        dependent
                    );
                }
            } else {
                println!("flowchart TD");
                for (dependent, dep) in &edges {
                    println!(
                        "    \"{dep}\"[\"{} {dep}\"] --> \"{dependent}\"[\"{} {dependent}\"]",
                        glyph_of(dep),
                        glyph_of(dependent)
                    );
                }
            }
        }

        Cmd::Show { names } => {
            let mut details = Vec::new();
            let mut unknown = Vec::new();
            for name in names {
                match tools::detail_opt(&project, name)? {
                    Some(d) => details.push(d),
                    None => unknown.push(name.clone()),
                }
            }
            if let [miss] = unknown.as_slice() {
                anyhow::bail!("unknown plan '{miss}'");
            }
            if !unknown.is_empty() {
                anyhow::bail!("unknown plans: {}", unknown.join(", "));
            }
            if cli.json {
                if details.len() == 1 {
                    println!("{}", serde_json::to_string_pretty(&details[0])?);
                } else {
                    println!("{}", serde_json::to_string_pretty(&details)?);
                }
                return Ok(());
            }
            for d in &details {
                println!(
                    "{}",
                    tools::render_detail(
                        &d.plan,
                        &d.depends_on,
                        &d.dependents,
                        &d.todos,
                        &d.notes,
                    )
                );
            }
        }

        Cmd::Search { query } => {
            if cli.json {
                let hits = db::search(&conn, query)?;
                println!("{}", serde_json::to_string_pretty(&hits)?);
                return Ok(());
            }
            println!("{}", tools::search_impl(&project, query)?);
        }

        Cmd::Ready { after_id } => {
            let scores = db::unlock_scores(&conn)?;
            let mut plans = db::ready(&conn)?;
            if let Some(min) = after_id {
                plans.retain(|p| p.id > *min);
            }
            let plans = db::priority_sort(plans, &scores);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&plans)?);
                return Ok(());
            }
            for p in &plans {
                let score = scores.get(&p.name).copied().unwrap_or(0);
                println!(
                    "{} {} — unlocks {} — {}",
                    tools::glyphs(&p.status),
                    p.name,
                    score,
                    p.title
                );
            }
            if plans.is_empty() {
                println!("nothing ready; everything is blocked or done");
            }
        }

        Cmd::Add {
            name,
            title,
            branch,
            goal,
            context,
            definition_of_done,
            review_type,
            status,
            depends_on,
        } => {
            // Validate everything before writing: a rejected add must not
            // leave a half-created plan behind.
            for dep in depends_on {
                if db::get(&conn, dep)?.is_none() {
                    anyhow::bail!("unknown dependency plan '{dep}'");
                }
            }
            db::with_immediate(&conn, |conn| {
                let plan = db::Plan {
                    id: 0, // AUTOINCREMENT assigns the next stable id.
                    name: name.clone(),
                    title: title.clone(),
                    branch: branch.clone().unwrap_or_default(),
                    status: status.clone(),
                    done_at: String::new(),
                    merge_commit: String::new(),
                    goal: goal.clone().unwrap_or_default(),
                    context: context.clone().unwrap_or_default(),
                    definition_of_done: definition_of_done.clone().unwrap_or_default(),
                    review_type: review_type.clone(),
                };
                db::insert(conn, &plan)?;
                if !depends_on.is_empty() {
                    db::set_deps(conn, name, depends_on)?;
                }
                Ok(())
            })?;
            let id = db::get(&conn, name)?.map(|p| p.id).unwrap_or(0);
            println!("added {name} (id {id})");
        }

        Cmd::Update {
            name,
            status,
            branch,
            merge_commit,
            goal,
            context,
            definition_of_done,
            review_type,
            clear_deps,
            depends_on,
        } => {
            let patch = db::Patch {
                title: None,
                branch: branch.as_deref(),
                status: status.as_deref(),
                merge_commit: merge_commit.as_deref(),
                goal: goal.as_deref(),
                context: context.as_deref(),
                definition_of_done: definition_of_done.as_deref(),
                review_type: review_type.as_deref(),
            };
            let deps: Option<Vec<String>> = if *clear_deps {
                Some(Vec::new())
            } else if depends_on.is_empty() {
                None
            } else {
                Some(depends_on.clone())
            };
            db::with_immediate(&conn, |conn| {
                db::update(conn, name, &patch)?;
                if let Some(deps) = deps {
                    db::set_deps(conn, name, &deps)?;
                }
                Ok(())
            })?;
            println!("updated {name}");
        }

        Cmd::Rename { name, new_name } => {
            db::rename(&conn, name, new_name)?;
            println!("renamed {name} -> {new_name}");
        }

        Cmd::Remove { name } => {
            db::delete(&conn, name)?;
            println!("removed {name}");
        }

        Cmd::Todo { cmd } => match cmd {
            TodoCmd::List { plan, status, all } => {
                if let Some(s) = status.as_deref()
                    && !db::TODO_STATUSES.contains(&s)
                {
                    anyhow::bail!("unknown todo status '{s}': use pending, in_progress, or done");
                }
                if cli.json {
                    if db::get(&conn, plan)?.is_none() {
                        anyhow::bail!("unknown plan '{plan}'");
                    }
                    let mut todos = db::todos_of(&conn, plan)?;
                    let visible = tools::visible_sections(status.as_deref(), *all);
                    todos.retain(|t| visible.contains(&t.status.as_str()));
                    println!("{}", serde_json::to_string_pretty(&todos)?);
                } else {
                    println!(
                        "{}",
                        tools::todo_list_impl(&project, plan, status.clone(), *all)?
                    );
                }
            }
            TodoCmd::Add { plan, text } => {
                let id = db::todo_add(&conn, plan, text)?;
                println!("todo {id} added to {plan}");
            }
            TodoCmd::Edit {
                id,
                text,
                status,
                order,
            } => {
                db::todo_edit(
                    &conn,
                    *id,
                    &db::TodoPatch {
                        text: text.as_deref(),
                        status: status.as_deref(),
                        order: *order,
                    },
                )?;
                println!("todo {id} updated");
            }
            TodoCmd::Remove { id } => {
                db::todo_remove(&conn, *id)?;
                println!("todo {id} removed");
            }
        },

        Cmd::Note { cmd } => match cmd {
            NoteCmd::Add { plan, text } => {
                let id = db::note_add(&conn, plan, text)?;
                println!("note {id} added to {plan}");
            }
            NoteCmd::Edit { plan, id, text } => {
                db::note_edit(&conn, plan, *id, text)?;
                println!("note {id} edited");
            }
            NoteCmd::Remove { plan, id } => {
                db::note_remove(&conn, plan, *id)?;
                println!("note {id} removed");
            }
        },

        Cmd::Export { path } => {
            let snap = snapshot::export(&conn)?;
            let count = snap.plans.len();
            snapshot::write(path, &snap)?;
            println!("exported {count} plans to {path}");
        }

        Cmd::Import { path, force } => {
            let snap = snapshot::read(path)?;
            let count = snapshot::import(&conn, &snap, *force)?;
            println!("imported {count} plans from {path}");
        }

        Cmd::Adopt => unreachable!("handled before opening the project"),
    }

    Ok(())
}
