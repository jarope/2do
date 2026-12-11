---
name: 2do
description: >-
  Read, create, and edit the user's 2DO task tracker — a native macOS app whose
  data lives as plain JSON files on disk. Use this skill WHENEVER the user
  mentions "2DO", asks to see/update/tick/check off their todos or tasks, wants
  to add or archive tasks, change a task's status, set or change a due date or
  deadline, add a calendar event (audit, review, meeting, external deadline),
  asks "what's due", "what's overdue" or "what's coming up", start a new
  project in 2DO, or asks "what's on my list" / "what's outstanding" in a
  context where 2DO is their tracker. Also use it before editing any
  tasks.json, state.json or index.json under a 2DO store, because those edits
  have a strict safe-edit protocol. Do not hand-edit a 2DO store without
  consulting this skill first.
---

# 2DO — task tracker (read + safe CRUD)

2DO is the user's personal, single-user task tracker: a native macOS (Tauri)
app whose entire state is plain, pretty-printed JSON files on disk. The whole
point of the design is that the data is human- and Claude-editable — so you
can do full CRUD on the user's tasks directly from a conversation, as long as
you follow the safe-edit protocol below. Getting that protocol wrong can
destroy the user's work, so it is not optional.

This skill is project-neutral: one store holds todos for any number of the
user's projects, each in its own folder inside it.

## The mental model

A **store** is one folder. Inside it, each **project** owns a folder with its
own content and progress:

```
<store>/
  index.json              the project list, and which project was open
  projects/<project-id>/
    tasks.json            that project's content — boards → sections → tasks, plus events
    state.json            that project's progress — {done, notes} by task id. The precious file.
    backups/              app-written timestamped copies, taken before each save
  _templates/             the skeleton a new project is built from — NOT a live project
  _themes/                theme files (not task data)
  exports/                notes / Markdown exports and shared projects (derived, never read back)
  2do.lock                present ONLY while the app is running — your go/no-go signal
```

Content and progress are deliberately split and joined by a stable task `id`.
That is why progress survives content edits — and why the `id` is sacred.
Ids (projects, boards, sections, tasks, events) are unique across the **whole
store**, not just one file.

Files named `tasks.pre-projects.json` / `state.pre-projects.json` at the store
root are leftovers from before projects existed. Ignore them; never edit them
expecting the app to notice.

**Always resolve the store path from config — never hardcode it**, because the
user can relocate the store via the app's Change… button and the config is the
single source of truth for where it currently is.

## Find the store before doing anything

The app config lives in the macOS app-support dir. Resolve the active store:

```bash
CFG="$HOME/Library/Application Support/uk.jrpc.twodo/config.json"
python3 -c "
import json, os
c = '$CFG'
d = json.load(open(c)).get('store_dir') if os.path.exists(c) else None
print(d or os.path.dirname('$CFG'))
"
```

That prints the store folder. Then read `<store>/index.json` to list the
projects (`projects[].id`, `title`, `archived`) and see which is `current`. A
project's files are at `<store>/projects/<id>/`. If the user doesn't name a
project, use the one they're clearly talking about, else `current` — and say
which you picked.

If you cannot reach the app-support dir (e.g. filesystem access is scoped to
the user's project tree), ask the user for the store path. Do not guess a
default; a wrong path leads to editing the wrong store.

## THE SAFE-EDIT PROTOCOL (read before any write)

2DO loads the store into memory at launch and rewrites a project's files on
every change. If you edit while the app is open, its next save either stops
with a "store changed on disk" prompt or — if the user picks *Overwrite* —
throws your edit away. Don't put them in that position. Follow this every time:

1. **Check the lock.** Look for `<store>/2do.lock` (store root, not the
   project folder).
   - **Present, and its `pid` is alive** (`kill -0 <pid>`) → the app is open.
     **STOP. Do not write.** Tell the user: "2DO is open — quit it first so my
     edit isn't overwritten."
   - **Present but the pid is dead** → stale lock from a crash; safe to
     proceed (the app clears it itself on next launch).
   - **Absent** → safe to proceed.
2. **Read before you write.** Read the real files from disk. Never edit from
   assumption about what's in them.
3. **Edit surgically.** Make the smallest change that does the job. Preserve
   every other entry exactly.
4. **Validate.** Confirm the files still parse before the user relaunches:
   ```bash
   P="<store>/projects/<project-id>"
   python3 -m json.tool "$P/tasks.json" > /dev/null && echo "tasks ok"
   python3 -m json.tool "$P/state.json" > /dev/null && echo "state ok"
   ```
   If the 2DO repo is on hand, `./scripts/validate.sh` goes further: required
   fields, duplicate ids across the store, and bad dates.
5. **Hand back.** Tell the user to relaunch 2DO to see the change.

If you cannot run the validator (no shell on the user's machine), verify
structurally by reading the edited region back and checking braces, commas, and
that the edited object is well-formed — then say you've done a structural check
and recommend the user run the one-liner before relaunching.

## THE HARD RULES (violating these corrupts data)

- **Never change or reuse an `id`.** A task id is the anchor for progress.
  Change it and the ticks/notes in `state.json` orphan (they stay in the file
  but nothing reads them). Reuse it and two tasks share one set of progress.
  Treat ids as write-once. New item → new id, unique across the whole store.
- **Never edit while `2do.lock` names a live process.** No exceptions.
- **No duplicate ids anywhere in the store.** After any bulk paste, check —
  including other projects' `tasks.json`.
- **Never delete to remove.** Set `"archived": true` — the app hides archived
  items and can reveal them again; nothing is truly lost. This applies to
  events too.

## tasks.json shape (`projects/<id>/tasks.json`)

```jsonc
{
  "schema": 2,
  "boards": [
    {
      "id": "unique-board-id",        // REQUIRED, unique across the store
      "no": "8",                      // display prefix → tasks read 8.1, 8.2… (null = none)
      "title": "Board title",         // REQUIRED
      "desc": "One-line board summary",
      "archived": false,
      "sections": [
        {
          "id": "unique-section-id",  // REQUIRED, unique
          "title": "",                // "" → renders flat (no header); a name → collapsible group
          "archived": false,
          "tasks": [
            {
              "id": "unique-task-id", // REQUIRED, unique, anchors progress
              "no": null,             // null → number derived from board prefix + position
              "title": "Task title",  // REQUIRED
              "detail": "Free text. Line breaks preserved. Not markdown.",
              "status": "ready",      // ready | progress | blocked  (anything else → no pill)
              "due": "2026-12-19",    // optional deadline, YYYY-MM-DD — omit for none
              "std": [                // optional standards chips
                { "scheme": "9001",  "clause": "Cl.9.2" },
                { "scheme": "27001", "clause": "A.5.7" }
              ],
              "links": [              // optional
                { "kind": "doc",  "label": "A file",       "url": "file:///…" },
                { "kind": "chat", "label": "A chat",       "url": "https://…" },
                { "kind": "task", "label": "Cross-link",   "url": "2do://task/<id>" }
              ],
              "archived": false
            }
          ]
        }
      ]
    }
  ],
  "events": [                         // optional — calendar entries that aren't tasks
    {
      "id": "surveillance-audit",     // REQUIRED, unique across the store
      "title": "Surveillance audit",     // REQUIRED
      "date": "2027-01-18",           // REQUIRED, YYYY-MM-DD
      "end": "2027-01-20",            // optional — multi-day; must be on/after date
      "time": "09:30",                // optional free text ("09:30", "am")
      "detail": "On site, Lab 2",
      "archived": false
    }
  ]
}
```

Notes: **array position governs display order** (reorder by moving the object,
not by editing an `order` field — the app rewrites `order` to match position).
`std[].scheme` of `9001`/`27001` get labelled ISO chips; other values render as
plain chips. `links[].kind` is `chat`/`doc`/`task`; `2do://task/<id>` and
`2do://board/<id>` URLs navigate inside the app. `status` is exactly `ready`,
`progress`, or `blocked`.

## Due dates and the calendar

2DO has a **Calendar** view (⌘⇧C, or 📅 at the top of the rail) showing, for
the open project, every task with a `due` date and every `events` entry.
Open tasks past their date show as overdue; done ones are struck through.

- **Date format is strict:** `"YYYY-MM-DD"` and a real day (`2026-02-30` is
  rejected by Validate). It is a calendar day, not a timestamp — no time, no
  timezone. Convert anything the user says ("next Friday", "end of Jan",
  "19/12") to this form yourself, using today's date, and **state the date you
  resolved it to** so the user can catch a misread (UK users mean DD/MM).
- **To clear a due date**, remove the `due` key. Don't write `""` or `null`.
- **`due` is a deadline, not progress.** Being done still lives in
  `state.json`; a ticked task with a past `due` is fine and is not overdue.
- **Task or event?** If it's work to be completed and ticked off, it's a task
  with a `due`. If it's something that happens on a date — an audit, a review
  meeting, a regulator's deadline, a holiday — it's an `event`. When the user
  says "the audit is on the 18th, I need the pack ready by the 14th", that is
  one event (the audit) plus a task with `due` (the pack).
- **Events belong to the project**, at the top level of its `tasks.json`
  beside `boards` — not inside a board. Add the `events` array if it isn't
  there. Mint an id from the title (lower-case, hyphenated), unique across the
  store.
- `end` is only for spans of more than one day; leave it out otherwise. It
  must not be before `date`.

**Answering "what's due / overdue / coming up"** — read (don't write) every
live project's `tasks.json` and `state.json`. A task is overdue when it has a
`due` earlier than today, is not `archived`, and is not `done` in
`state.json`. Skip archived boards and sections too. Group by project, sort by
date, and include events in the window asked about. Reading is safe while the
app is open; only writes need the lock check.

## state.json shape (`projects/<id>/state.json`)

```jsonc
{
  "schema": 1,
  "tasks": {
    "<task-id>": { "done": true, "notes": "Free text. \\n for line breaks." }
  },
  "view": { "board": "<board-id>", "collapsed": {}, "filter": "open" }
}
```

Keys must match task ids in that project's `tasks.json`. A task with no entry
here is simply not done. Orphan keys (no matching task) are ignored, not
errors — but they're a sign an id changed, which shouldn't happen. Events have
no progress and never appear here.

**Bulk-tick** by adding entries — the common, high-value edit:
```jsonc
"tasks": {
  "some-task": { "done": true, "notes": "" },
  "other-task": { "done": true, "notes": "" }
}
```

When you tick something the user actually completed, keep it truthful — don't
tick work that isn't really done just because a detail field mentions "DONE".
And when you add a tick from a conversation, a short note saying so (date +
basis) makes the provenance clear later.

## Common operations

**Tick / untick a task** → edit `state.json`, set `done` on that task's id.
**Add a task** → append a task object (fresh unique id) to the right section's
`tasks` array in `tasks.json`. Progress starts empty (not done).
**Change status** → edit the task's `status` in `tasks.json` (this is not the
same as done — status is workflow state, done lives in `state.json`).
**Set / move / clear a deadline** → set the task's `due` (`YYYY-MM-DD`), or
remove the key to clear it.
**Add an event** → append to the project's top-level `events` array (create it
if absent): `id`, `title`, `date`, and optionally `end`, `time`, `detail`.
**Archive** → set `"archived": true`; never delete. Works for events too.
**Move a task between boards** → cut the whole task object, paste into the other
section's array, keep its `id` — progress follows automatically. Moving it to
another *project* also means moving its entry from that project's `state.json`
to the other's.
**Add a link to a task** → when the user asks to "add a link" (to a chat, doc,
or another task), the default is a clickable **chip**: append a `links` entry to
the task object in `tasks.json` — `{ "kind": "chat"|"doc"|"task", "label": "...",
"url": "..." }`. This is the first-class, clickable form and is almost always
what "add a link" means. Only put a link in `state.json` `notes` as *well* (as
plain-text URL) when the user specifically says "in the notes", or wants the
provenance recorded as a note. If unsure, do the chip. `kind: "chat"` →
`https://claude.ai/chat/<id>`; `kind: "doc"` → a `file:///…` or `https://…` URL;
`kind: "task"` → `2do://task/<id>`.
**Reorder** → move objects within the array.

## Getting a chat URL for a chat-link chip

A `kind: "chat"` link needs the conversation's own `claude.ai/chat/<id>` URL.
You cannot read the URL of the conversation you are *currently in* — a chat can't
see its own id. Three ways to obtain one:

- The user pastes it from their browser's address bar.
- It already appears somewhere in context (a file, a screenshot, an earlier
  message).
- You retrieve it with the past-chats tools: `conversation_search` /
  `recent_chats` return each matching conversation with a `url`. Note the current
  chat won't appear in its own search — only a *different* chat can surface it.

Practical retrieval note: `conversation_search` is topic-weighted, so a chat that
only *mentions* a phrase in passing (rather than being *about* it) can be missed;
`recent_chats` lists by recency regardless of topic and is more reliable when you
know the chat is recent. Never invent or guess a chat id — if you can't obtain
the real URL, ask the user for it rather than fabricating one.

## Starting a new project

Prefer letting the app do it: **＋ Project** in the rail builds the project
from `_templates/tasks.json`, mints fresh ids, and registers it in
`index.json`. Suggest that first.

If the user wants it done by hand (app quit, lock checked):

1. Pick a project id: lower-case, hyphenated, unique across the store.
2. Create `<store>/projects/<id>/` with a `tasks.json` and `state.json`.
   Start from `<store>/_templates/` if present — but **re-mint every id in
   it**, since the template's placeholder ids may already be in use. Otherwise
   seed minimal valid files:
   ```json
   { "schema": 2, "boards": [ { "id": "<id>-backlog", "title": "Backlog", "sections": [ { "id": "<id>-main", "title": "", "tasks": [] } ] } ] }
   ```
   ```json
   { "schema": 1, "tasks": {}, "view": { "filter": "open" } }
   ```
3. Add an entry to `index.json`'s `projects` array:
   `{ "id": "<id>", "title": "<Project title>", "desc": "", "archived": false }`.
   Optionally set `"current": "<id>"` so it opens on launch.
4. Validate all three files, then tell the user to relaunch.

Never write the app's own `config.json` — that only says where the store is.

## Recovering a broken store

If the app won't launch cleanly after an edit, the JSON is probably malformed.
2DO itself quarantines a file it can't parse and recovers from the newest good
backup, explaining what it did in a banner — but fix the cause. Run the
json.tool validator to get the line/column, or roll back:

```bash
P="<store>/projects/<project-id>"
ls -t "$P/backups/"                      # tasks.<YYYYMMDDTHHMMSS>.json, state.<…>.json
cp "$P/backups/tasks.<newest-stamp>.json" "$P/tasks.json"
```

Content is reproducible, progress is not — so when in doubt, restore
`tasks.json` and leave `state.json` alone; progress is keyed by id and
reattaches to the restored tasks.

## What the app normalises

On its next save the app rewrites `tasks.json` from memory: comments stripped
(so leave none — the JSONC above is for humans only), key order normalised,
two-space indent, `order` fields resequenced to match position, timestamps
refreshed, omitted fields written with defaults (a task with no `due`, and a
project with no events, stay without those keys). None of that changes
meaning; it just makes the post-edit diff larger than your edit.
