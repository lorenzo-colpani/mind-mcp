---
name: plans-write
description: How to write and maintain mind plans correctly. Use when creating a plan, recording decisions, working steps, completing or reordering work — covers add, update, todo, note, the lifecycle rules, and what belongs in each field.
---

# Writing plans

The registry changes only through the `mind` CLI. `plans.db` is
machine-local state outside every work tree: never stage it, never edit
it by hand, never copy it between repos.

## Create a plan

```sh
mind add <name> "<title>" \
  --goal "..." \
  --context "..." \
  --definition-of-done "..." \
  --review quick \
  --depends-on <other-plan>
```

- `name`: kebab-case topic slug. The name is the mutation handle for
  life; the id is assigned automatically and never reused.
- `goal`: what the plan delivers. One to three short sentences.
- `context`: the user's raw words plus findings and locked decisions.
  The next agent reads only this — write it so a fresh session can
  execute without re-asking.
- `definition-of-done`: behavioral. "A user can do X; the screen shows
  Y." A browser pass belongs in every DoD that touches rendered pages.
- `review`: quick by default; deep only when asked.
- `depends-on`: real blockers only. There is no manual ordering — the
  dependency graph is the only sequencing tool.

## Work a plan

```sh
mind update <name> --status in_progress
mind todo list <name>
mind todo edit <id> --status in_progress    # before you start a step
mind todo edit <id> --status done           # when it is finished
mind note add <name> "decision, finding, or open point"
```

- Steps live in the registry, not in a session todo list. Never skip a
  status.
- Notes carry the decisions, rejected alternatives, and verified facts
  as they happen — the next reader needs them. `mind note edit|remove`
  rewords or drops a note when privacy demands it.
- Everything persists in the registry: no side files, no discussion.md.

## Finish a plan

1. Run the review gate the plan names (`review_type`: deep, quick,
   none). Fix every valid finding.
2. Record the landing:

```sh
mind update <name> --status done --merge-commit <hash>
```

`done_at` stamps automatically on the done transition and clears if the
plan reopens. Never set dates by hand.

## Maintain

```sh
mind update <name> --goal "..."        # patch any record field
mind rename <old> <new>                # deps, todos, notes follow
mind remove <name>                     # deletes todos and notes too
mind export plans-export.yaml          # deterministic YAML snapshot
```

- `remove` is destructive: it takes the todos and notes with the plan.
  Refine instead of remove whenever history matters.
- Snapshots are generated artifacts. The merger lands a
  `chore(plans): registry snapshot` commit after every merge; never
  hand-edit one.
