# Editing the 2DO store by hand

The store is plain, pretty-printed JSON, on purpose. Bulk edits, find-and-replace
across a board, pasting in a batch of tasks, or fixing something at three in the
morning are all easier in an editor than in a UI — so nothing here is hidden or
encoded, and every field means what it says.

This is the reference for doing that safely.

---

## The two rules

**1. Quit 2DO before you edit `tasks.json`.**

2DO reads the store into memory at launch and writes the whole thing back on
every change. It does not watch the file, so the app's copy and yours diverge
the moment you start typing.

This is now a *preference*, not a tightrope. If 2DO tries to save over a file
that changed on disk since it loaded it, it stops and asks — **Reload from
disk** (take your edit, drop the app's) or **Overwrite with 2DO's version**
(drop your edit). Nothing is silently clobbered either way. Quitting first is
still simpler.

**2. Validate before you relaunch.**

```bash
./scripts/validate.sh
```

That runs the same checks the app runs at load — JSON parse, required fields,
duplicate ids, orphaned progress — and prints exactly what and where. There's a
**Validate…** button in Preferences that does the same thing. Exit code is 0
for clean, 1 for problems.

Getting it wrong is no longer fatal — see [If you break it](#if-you-break-it) —
but knowing before you relaunch is nicer than finding out after.

---

## Where the files are

**The store folder is not a fixed path — always resolve it.** It is wherever
`store_dir` in `config.json` points, and **Change…** in Preferences can move
it at any time. Anything that touches the store — you, a script, an editor macro —
should read the location rather than assume it:

```bash
# config.json's own location IS fixed: it's the pointer to the relocatable store
CFG="$HOME/Library/Application Support/uk.jrpc.twodo/config.json"
STORE="$(python3 -c "
import json,os
p=os.path.expanduser('$CFG')
d=json.load(open(p)).get('store_dir') if os.path.exists(p) else None
print(d or os.path.dirname(p))")"
echo "$STORE"
```

The app shows the resolved folder along the bottom of its window with
**Reveal** beside it, tagged `default` or `custom`. Wherever it resolves to,
the folder looks like this:

```
<store>/
  index.json                   the project list, and which one was open
  projects/
    office-move/               one folder per project
      tasks.json               that project's boards → sections → tasks
      state.json               that project's ticks + notes, by task id
      backups/                 last 20 of each, timestamped
    va-platform/
      tasks.json
      state.json
      backups/
  _templates/                  skeletons a new project is built from
    tasks.json
    state.json
  _themes/                     one JSON file per theme
    fascia.json
    gruvbox-dark.json
  exports/                     generated exports; nothing reads these back
  2do.lock                     present only while the app is running
```

**A project folder is self-contained.** That is the point of the layout: to
hand someone a project you can copy its folder, and a file going bad costs one
project rather than the lot. The app's **Share this project…** writes a single
`.2do.json` bundle instead, and lets you choose whether your ticks and notes
travel with it — worth preferring when you don't want your working notes
circulated, since a copied folder includes `backups/` and therefore your older
notes too.

`config.json` is **not** in the store folder — it stays in the app-data folder,
because it is the pointer that says where the store went.

### `index.json`

Small on purpose: it is the one file that must always be readable.

```jsonc
{
  "schema": 2,
  "generated": "2026-08-20T15:12:04Z",
  "current": "office-move",          // which project the app had open
  "projects": [
    {
      "id": "office-move",           // REQUIRED · must match the folder name
      "title": "Office move",        // REQUIRED
      "desc": "Everything for the move to the new office in March.",
      "order": 0,
      "archived": false
    }
  ]
}
```

The `id` **is** the folder name under `projects/`. Renaming a project is just
`title`; renaming the id means renaming the folder to match, and there is no
reason to.

---

## `_templates/` — the shape of a new project

Two files, laid down in the store on first launch and yours to edit:

| File | What it is |
| --- | --- |
| `_templates/tasks.json` | **The skeleton every new project is built from.** Edit it and the next project you create starts that way. |
| `_templates/state.json` | The shape of a progress file, for reference when building one by hand. |

They are also baked into the app binary, so:

- **Editing one is safe** — 2DO writes these only when they're *missing*, so it
  will never clobber your version.
- **Deleting one restores it** — the built-in copy is written back on the next
  launch.
- **Breaking one is not fatal** — the store still opens, and `--validate`
  reports it as a warning. Only *creating a project* fails until it's fixed,
  and the error names the file and the line.

Both templates carry `_note`, `_example_task` and `_field_notes` keys that
document the format inline. **Keys beginning with `_` are ignored by the app**
and are dropped the first time it rewrites a file — they exist so the template
can explain itself to whoever opens it next, including a Claude session.

### Building a project by hand

The template's placeholder ids are re-minted automatically when 2DO creates a
project from it, so they're safe to leave alone. Doing it by hand instead means
picking your own, and they must be unique across the **whole store**:

```bash
PROJ="my-project"
mkdir -p "$STORE/projects/$PROJ"
cp "$STORE/_templates/tasks.json" "$STORE/projects/$PROJ/tasks.json"
cp "$STORE/_templates/state.json" "$STORE/projects/$PROJ/state.json"
# then edit both, and add the index entry — see _index_entry in the template
```

The folder name under `projects/` **must** match the `id` in the `index.json`
entry. 2DO does not discover folders on its own: a project with no index entry
is invisible, and an index entry with no folder is reported as missing.

Run `./scripts/validate.sh` before relaunching and it will tell you if the ids
collide or a required field is absent.

---

## `_themes/` — the look, as files

One JSON file per theme, laid down on first launch and yours to edit. Same
promises as `_templates/`: **written only when missing**, **restored by
deleting**, **not fatal when broken**.

| File | What it is |
| --- | --- |
| `_themes/fascia.json` | The default. Every token 2DO understands, with the built-in values — the one to copy. |
| `_themes/gruvbox-dark.json` | Gruvbox, mapped onto those tokens. Carries `_source` and `_licence` notes, which is what `_`-prefixed keys are for. |
| `_themes/<anything>.json` | Your own: made with **New Theme…**, brought in with **Import Theme…**, or written by hand. A store from before 0.12 may also hold `plvs-ultra.json` — now an ordinary theme of yours, no longer rewritten if deleted. The importable copy lives in the repo at `extras/themes/plvs-ultra.json`. |

Fathom's 18 palette themes (Solarized, Nord, Dracula, …) are compiled into the
app rather than written here. A file in `_themes/` with the same id replaces
the built-in one.

**Palette form.** Instead of tokens, `dark` / `light` may hold a short palette:
`background` and `text` (required) plus any of `window`, `hover`, `text2`,
`text3`, `separator`, `accent`, `success`, `warning`, `danger`, `folder`. 2DO
works the 39 tokens out from it; a real token beside it wins. This is what the
theme maker and Import Theme write.

A theme file is three things: a little metadata, an optional `fonts` object,
and one or both of `dark` / `light` — maps of token name to CSS value.

```json
{
  "id": "midnight",
  "name": "Midnight",
  "_why": "notes live in _-prefixed keys, as everywhere else in the store",
  "fonts": { "ui": "\"Inter\", \"Helvetica Neue\", sans-serif" },
  "dark": { "panel-2": "#0b0d14", "accent": "#5b8dd9" }
}
```

**Anything you leave out falls back** to the palette compiled into the app.
That is the whole safety story: a two-token theme is a valid theme, a
half-finished one renders fine, and there is no way to write a file here that
leaves 2DO unstyled. Which also means a token you *think* you set and spelled
wrong will silently do nothing — so:

- Token names are the CSS names **without** the `--`: `panel-2`, not
  `--panel-2`. Both work; the prefix is stripped.
- Names are `[a-z][a-z0-9-]*`. `Panel2`, `panel 2` and `9lives` are not tokens
  and are reported.
- `_`-prefixed keys are notes and are skipped in silence, at the top level and
  inside `dark` / `light` alike.
- Values are limited to colours, gradients, shadows, lengths and font stacks.
  Anything containing `url(`, `;`, `{`, `}`, a comment or an unbalanced bracket
  is dropped **and named** — in Preferences, and in `validate.sh`.

Editing a theme is the one hand-edit that does **not** need 2DO closed. Theme
files are not the store's data: nothing in the app rewrites them, so there is
nothing to clobber. Save the file, then Preferences → **Reload themes**, and
the window changes without a relaunch.

```bash
# start from the default, then edit
cp "$STORE/_themes/fascia.json" "$STORE/_themes/midnight.json"
# id and name default to the filename, so this alone is enough to be offered
./src-tauri/target/release/twodo --validate   # or Preferences → Reload themes
```

The 39 tokens are listed in full in `fascia.json`. Fascia and Gruvbox Dark
define all of them in both modes, which is what makes them interchangeable — a
theme meant to swap in cleanly should do the same, and copying one gives you
that for free.

---

## `2do.lock` — check this before you edit

While 2DO is open it keeps a lock file in the store folder:

```jsonc
{
  "pid": 86936,                        // the process holding the store
  "started": "2026-08-20T14:29:18Z",   // when it took the lock
  "app": "2DO"
}
```

**It is cooperative, not enforced.** Nothing stops you writing to the store
while it exists — it is there so that you, a script, or an editor macro can
*ask* whether the app has the files open, and back off:

```bash
if [ -f "$STORE/2do.lock" ] && kill -0 "$(python3 -c "
import json;print(json.load(open('$STORE/2do.lock'))['pid'])")" 2>/dev/null; then
  echo "2DO has the store open — quit it before editing."
  exit 1
fi
```

The `kill -0` matters. A crash leaves the lock behind with a dead pid, and a
lock whose process is gone means nothing. 2DO applies the same test itself: on
launch, a lock naming a dead process is cleared without comment, so a crash can
never wedge the app out of its own store. A lock naming a *live* process is
reported in the banner and then taken over anyway — this is a single-user tool,
and last write wins.

The lock is removed on a clean quit, and it moves with the store if you
relocate it.

---

## `projects/<id>/tasks.json`

One per project. Three levels inside it: **boards** contain **sections**
contain **tasks**.

```jsonc
{
  "schema": 1,
  "generated": "2026-08-20T13:39:02Z",   // rewritten by the app on every save
  "source": "created from _templates/tasks.json",
  "boards": [
    {
      "id": "supplier-review",            // REQUIRED · unique across the file
      "no": "2",                          // display prefix → tasks read 2.1, 2.2
      "title": "Supplier review",   // REQUIRED
      "desc": "Annual check of every critical supplier…",
      "order": 1,                         // bookkeeping — see below
      "archived": false,
      "sections": [
        {
          "id": "sr-main",                // REQUIRED · unique across the file
          "title": "",                    // "" → renders flat, no header
          "order": 0,
          "archived": false,
          "tasks": [
            {
              "id": "sr-letters",         // REQUIRED · unique · anchors progress
              "no": null,                 // null → number derived from position
              "title": "Send the annual questionnaire",   // REQUIRED
              "detail": "One per supplier on the approved list…",
              "status": "ready",          // ready | progress | blocked
              "due": "2026-12-19",        // optional · YYYY-MM-DD · shows on the Calendar
              "std": [
                { "scheme": "27001", "clause": "A.5.19 / A.5.22" },
                { "scheme": "9001",  "clause": "Cl.7.4" }
              ],
              "links": [
                {
                  "kind": "chat",         // chat | doc | task
                  "label": "Questionnaire drafting chat",
                  "url": "https://claude.ai/chat/<id>"
                }
              ],
              "order": 0,
              "archived": false
            }
          ]
        }
      ]
    }
  ],
  "events": [                             // optional · project-level calendar entries
    {
      "id": "surveillance-audit",         // REQUIRED · unique across the store
      "title": "Surveillance audit",      // REQUIRED
      "date": "2027-01-18",               // REQUIRED · YYYY-MM-DD
      "end": "2027-01-20",                // optional · multi-day, on or after date
      "time": "09:30",                    // optional · free text
      "detail": "On site, Lab 2",
      "archived": false
    }
  ]
}
```

### Field reference

| Field | Notes |
| --- | --- |
| `id` | **Unique across the whole file**, and the anchor for progress. Change one and its ticks and notes orphan — they stay in `state.json` but nothing reads them any more. Treat ids as write-once. |
| **array position** | **This is what governs display order.** To reorder, move the object within its array. |
| `order` | Bookkeeping only. Written by the app, never read by it. Don't hand-maintain it — it gets resequenced to match array position on the next write. |
| `no` (board) | Short display prefix. `"8"` makes its tasks read 8.1, 8.2 … `null` or absent means no prefix. |
| `no` (task) | An explicit override, e.g. `"X.4"`. `null` means "derive from the board prefix and my position" — which is what you normally want. |
| `title` | Required on boards and tasks. Plain text. |
| `detail` | Plain text, rendered with line breaks preserved. Not Markdown, not HTML. |
| `status` | Exactly `"ready"`, `"progress"` or `"blocked"`. Anything else renders with no status pill — harmless, not a crash, but not what you meant. |
| `std[].scheme` | `"9001"` and `"27001"` get labelled chips ("ISO 9001 Cl.7.4"). Any other value renders as a plain chip showing just the clause text. |
| `links[].kind` | `"chat"` 💬, `"doc"` 📄, `"task"` 🔗. Unknown kinds fall back to the chat style. |
| `links[].url` | `http(s)://` and `file:///` open externally. `2do://task/<id>` and `2do://board/<id>` are followed **inside** 2DO. |
| `archived` | `true` hides the item. Nothing is ever deleted; the **Archived** button in the rail reveals archived items again. |
| `due` (task) | Optional action deadline, `YYYY-MM-DD` and a real day. Absent means no deadline. Dated tasks appear on the **Calendar**; open ones past their date read as overdue. Validate flags anything that isn't a date. |
| `events` | Optional, beside `boards`. Dated things that aren't tasks — audits, reviews, external deadlines. `date` required; `end` (on or after `date`) makes it span days; `time` is free text. Event ids share the store-wide uniqueness rule. Archived, never deleted. |
| `section.title` | `""` renders the section flat — no header, no collapse control. Give it a name and the collapsible grouping appears. |

### Minimum viable objects

Everything not listed as required has a default, so you can paste in something
this small and let the app fill in the rest on its next write:

```jsonc
{ "id": "my-task", "title": "Do the thing" }              // a task
{ "id": "my-section" }                                     // a section
{ "id": "my-board", "title": "New board" }                 // a board
```

An entirely empty `{}` is even a valid `tasks.json` — it just means no boards.

---

## `projects/<id>/state.json`

A flat map from task id to progress, for that project's tasks only. This is
the file that matters.

```jsonc
{
  "schema": 1,
  "updated": "2026-08-20T13:31:54Z",     // rewritten on every save
  "tasks": {
    "sr-letters": {
      "done": true,
      "notes": "Sent 3 Feb — replies chased 17 Feb.",
      "updated": "2026-08-20T12:27:47+00:00"
    }
  },
  "view": {
    "board": "supplier-review",                  // board open when you last quit
    "collapsed": {                        // section ids AND task ids, mixed
      "some-section-id": true,            //   a collapsed section
      "sr-letters": true                  //   a task folded to its headline
    },
    "filter": "open"                      // all | open | done | blocked
  }
}
```

| Field | Notes |
| --- | --- |
| keys of `tasks` | Must match task ids in `tasks.json` exactly. Keys with no matching task are ignored — not an error, and not cleaned up. |
| `done` | `true` / `false`. A task with no entry here is simply not done. |
| `notes` | Plain text. Use `\n` for line breaks. |
| `updated` | Stamped by the app. Hand-set it or leave it — nothing depends on it. |
| `view` | Pure UI state. Safe to delete the whole object; it rebuilds on next launch. |
| `view.collapsed` | One map for both collapsed **sections** and tasks folded to their **headline** — safe to mix, because task and section ids are unique across the whole store. Only `true` entries are written; anything absent is expanded. An entry for an id that no longer exists is ignored. |

**Bulk-ticking** is the obvious win here. To mark a batch done, add entries:

```jsonc
"tasks": {
  "rc-push":   { "done": true, "notes": "" },
  "rc-verify": { "done": true, "notes": "" }
}
```

---

## Common edits

**Reorder tasks** — move the objects within the `tasks` array. Ignore `order`.

**Move a task to another board** — cut the whole task object out of one
section's `tasks` array and paste it into another's. Keep its `id` and its ticks
and notes follow it automatically, because progress is keyed by id, not location.

**Move something to another project** — do this in the app, not by hand. The
content and the progress live in two different files there, so a hand move
means cutting the task from one `tasks.json`, pasting it into another, *and*
moving its entry between the two `state.json` files. The app's board editor
(Project) and task editor (Board / section) do both halves for you.

**Split a board into sections** — add a second object to the board's `sections`
array with a non-empty `title`, and move task objects into it. The collapsible
section UI appears as soon as any section is named.

**Add a cross-board link** — add to the task's `links`:

```jsonc
{ "kind": "task", "label": "See the contract renewal", "url": "2do://task/renew-contract" }
```

**Retitle anything** — safe. Titles are display only; nothing keys off them.

**Renumber a board** — change its `no`. All its tasks renumber automatically,
since task numbers are derived from the prefix plus position.

---

## What the app rewrites

On its next save, 2DO rewrites the whole of `tasks.json` from memory. That means
your edits are preserved in content but normalised in form:

- **Comments are lost.** The `jsonc` above is for this document — real JSON has
  no comments, so don't leave any in the file.
- Key order is normalised to the struct order.
- Indentation becomes two spaces.
- `order` fields are resequenced to match array position.
- `generated` / `updated` timestamps are refreshed.
- Fields you omitted are written out with their defaults.

None of that changes meaning. It just means the diff after a hand-edit will be
larger than the edit you made.

---

## If you break it

**Malformed JSON no longer stops 2DO launching.** It recovers and tells you,
rather than failing to open with the reason buried in stderr where you'd never
see it.

What happens when `tasks.json` won't parse:

1. Your file is **moved aside**, not destroyed — it becomes
   `tasks.broken.<timestamp>.json` in the same folder. The typo is still there
   for you to find and fix.
2. 2DO walks `backups/` newest-first for a copy that *does* parse, and puts
   that back as `tasks.json`.
3. A banner appears above the board saying what failed, the parse error, which
   backup it recovered from, and where your broken copy went.

If nothing in `backups/` parses either, 2DO starts with an **empty but valid**
store and says so in red. Your broken file is still quarantined beside it. You
get a running app and a clear message in every case.

The same applies to `state.json`, with one difference worth knowing: an empty
`state.json` means nothing is ticked, but the tasks themselves are untouched.

### Recovering deliberately

```bash
./scripts/validate.sh              # what exactly is wrong, and where

ls -t "$STORE/backups/"            # last 20 versions of each file
cp "$STORE/backups/tasks.20260820T133154.json" "$STORE/tasks.json"
```

Backups are per project, in `projects/<id>/backups/`, so a rollback only ever
affects the project you point it at.

Or start clean: delete a project's `tasks.json` and 2DO writes an empty one on
next launch. **Keep its `state.json`** — your ticks and notes are keyed by task
id, so they reattach the moment those ids exist again (from a backup, or from a
shared copy of the same project).

That last point is the payoff of splitting the two files: the content is
reproducible, your progress is not, and they can't take each other down.

---

## Handy one-liners

The full check, which is the same code the app runs at load — so the validator
and the loader can never disagree about what "valid" means:

```bash
./scripts/validate.sh          # 0 clean · 1 problems · 2 store not found
```

For a quick look without it, having resolved `$STORE` as above:

```bash
python3 -m json.tool "$STORE/index.json" > /dev/null && echo "index ok"
for d in "$STORE"/projects/*/; do
  python3 -m json.tool "$d/tasks.json" > /dev/null && echo "$(basename "$d") tasks ok"
  python3 -m json.tool "$d/state.json" > /dev/null && echo "$(basename "$d") state ok"
done
```

`validate.sh` is a thin wrapper around `2DO --validate`, so it needs the app to
have been built at least once. It resolves the store from `config.json` itself.

There is also `2DO --migrate`, which opens the store exactly as the app would —
upgrading an older layout if it finds one — and prints what happened and what
each project holds, without putting a window on screen.
