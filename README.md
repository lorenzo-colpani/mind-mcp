# mind-mcp

Plan registry for projects. One SQLite database per project, stored
outside every work tree at `~/.config/opencode/mind/<repo-slug>/plans.db`
— machine-local, shared by every clone and worktree of the repo. The slug
derives from the origin remote URL (`owner-repo`), falling back to the
checkout-root basename for local-only repos. A legacy `plans.db` at the
repo root moves into the state dir on first open. One way in:

- **mind CLI** — the full surface: browse, mutate, snapshot

The database is the only live artifact. Portable YAML snapshots exist for
git history and machine moves (`mind export` / `mind import`).

## Install

```sh
cargo install --path . --bin mind
```

## Use

`cd` into a project, then:

```sh
mind board              # open work: active first, pending by unlock score
mind board --all        # include finished work, with done dates
mind board --after-id 42    # only plans with id > 42
mind tree               # graph of active work
mind show <plan>        # full record: id, goal, context, DoD, todos, notes
mind search "query"     # substring across plans, notes, todos; 10 hits or fewer renders full records
mind ready              # unblocked plans, gateway plans first
mind ready --after-id 42    # unblocked plans with id > 42
mind add <name> "<title>" --goal "..." --definition-of-done "..."
mind update <name> --status done --merge-commit abc1234
mind todo list <plan>   # open todos (in_progress, pending); --all adds done
mind todo add <plan> "step" / mind todo edit <id> --status done
mind note add <plan> "decision or finding"
mind note edit <plan> <id> --text "new wording"   # rewrite in place
mind note remove <plan> <id>   # delete the row
mind rename <old-name> <new-name>   # deps, todos, notes follow
mind remove <name>
mind export [path]      # deterministic YAML snapshot (plans-export.yaml)
mind import <path> --force   # restore; refuses a non-empty registry
```

Add `--json` to read commands for scripting.

## Plan shape

A plan record: a stable `id` (assigned once, never reused), `title`,
`goal`, `context`, `definition_of_done`, `review_type`
(`deep|quick|none`), `branch`, `status`
(`pending|in_progress|partial|done`), an automatic `done_at` stamp
(set on the done transition, cleared on reopen), `merge_commit`, and
`depends_on`. Steps live as todos (`pending|in_progress|done`).
Decisions, findings, and open points go to the plan's notes. `mind
note edit|remove <plan> <id>` rewords or drops a note — privacy beats
history when wording must not survive into the export.

There is no manual ordering. The name is the mutation handle; the id is
the short reference. Run priority derives from the graph: active work
first, pending plans by unlock score (how many not-done plans a
completion makes reachable), lowest id on ties, done work last. To
sequence work, declare real blockers with `--depends-on`.

## First run on an old project

`mind adopt` migrates a legacy setup in one step. It copies the old hidden
database (`~/.local/share/mind-mcp/`), imports `plans/<name>/` folders
(README sections become plan fields, steps become todos, discussion entries
become notes), then deletes the folders, `plans.md`, and `plans.yaml`.
Refuses to run when the registry already holds plans.

## Snapshots

The registry is machine-local state, like a dev database. Snapshots carry it
across machines and into git history:

```sh
mind export                # writes plans-export.yaml, byte-stable per state
mind export other.yaml     # any path
mind import plans-export.yaml --force   # replaces the local registry
```

The export is deterministic: the same registry state always produces the
same bytes, so committed snapshots diff cleanly. Restore needs `--force`
unless the local registry is empty.

## Worktrees and clones

The registry lives in the state dir, so a session inside a worktree
already shares one registry with every other checkout of the repo —
origin-derived slugs make trees, clones, and renames irrelevant.
`MIND_REPO` still pins the repo root when the process cwd is outside any
checkout; the root identifies the repo, and resolution maps it to the
state dir:

```sh
MIND_REPO=/path/to/main-checkout mind export
```

`MIND_STATE_HOME` moves the whole state dir (tests, isolation). One
registry per repo is enforced with words: a `repo-id` marker names the
repo each state dir hosts, and mismatches — a stray repo-root
`plans.db`, a marker naming a different repo, a slug that changed under
an existing registry — refuse with an explanation instead of silently
picking a file. `plans.lock` sits beside the database and serializes the
non-SQLite critical sections (migration, adopt); the landing lock for
git merges uses the same file.
