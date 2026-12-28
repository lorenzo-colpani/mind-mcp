---
name: plans-read
description: How to read a mind plan registry correctly. Use when picking work, checking the board, reading a plan, ranking candidates, or answering "what can run now" — covers ids, statuses, unlock scores, and the graph rules.
---

# Reading plans

The registry is one machine-local SQLite file per repo:
`~/.config/opencode/mind/<repo-slug>/plans.db`, outside every work tree.
The slug derives from the origin remote, so every clone and tree shares
one registry. Read it only through the `mind` CLI — never open the file.

## Commands

```sh
mind board              # open work: active first, pending by unlock score
mind board --all        # done rows included, with their done date
mind board --after-id 42    # only plans with id > 42
mind ready              # unblocked plans, gateway plans first
mind show <name>        # full record: goal, context, DoD, steps, notes
mind show <a> <b>       # several records at once
mind search "text"      # substring across plans, notes, todos
mind tree <name>        # one hop of dependencies and dependents
mind ready --json       # machine-readable output (--json works everywhere)
```

## What the columns mean

- `#` — the plan id. Stable for life, never reused after removal. It is
  a reference, not a position: "do plans after id 42" means
  `--after-id 42`.
- `STATUS` — pending, in_progress, partial, done. A plan starts only
  when every `depends_on` is done.
- `UNLOCKS` — how many not-done plans become reachable if this plan
  lands, direct and transitive. High means gateway plan: do it early to
  open parallel work. Done rows show the completion date there.
- `DEPENDS ON` — the hard ordering. Nothing else sequences work.

## Picking work

1. Run `mind ready`. Everything listed is safe to start.
2. Take the top: highest unlock score, lowest id on ties.
3. Never pick by id alone — a low-id plan may sit behind unfinished
   dependencies. The ready list already respects the graph.

## Reading one plan

`mind show <name>` is the whole truth: goal, context, definition of
done, steps, notes. Notes are the history — decisions, rejected
alternatives, verified facts. Read them before you question a choice.
Never read or edit `plans.db` by hand.
