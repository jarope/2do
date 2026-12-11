# 2DO

A lean, native **programme and task tracker** for macOS. Many small,
subject-contained boards rather than one enormous list, each with its own
progress, sitting on a real on-disk store you can open, read, diff and back up
— and that Claude can read and edit too, with the [2DO skill](#claude-skill).

Same stack as **Fathom**, **Aloft** and **Pattern Studio** (Tauri 2 — Rust
backend, a single vanilla `index.html`, no npm), themed with the light/dark
design system from the **Fascia** VST.

It started as a replacement for a browser-based board whose state lived in
`window.storage` — and did not survive. **Durability is the entire point**, so
the store is plain JSON on disk, every write is atomic, every write is backed
up, and nothing is ever hard-deleted.

## Install

2DO runs on macOS 11 (Big Sur) or later, on Apple Silicon and Intel.

**Homebrew**

```bash
brew tap jarope/2do
brew trust jarope/2do         # Homebrew 7+ asks you to trust third-party taps once
brew install --cask 2do
```

**Or download** the `.dmg` from
[Releases](https://github.com/jarope/2do/releases/latest) and drag 2DO to
Applications.

2DO is free software and isn't notarised by Apple (that needs a paid Apple
Developer account), so the first time you open a downloaded copy macOS will
refuse. Once, either:

- go to System Settings → Privacy & Security and click **Open Anyway**
  (on macOS 14 and earlier, right-click 2DO → **Open** also works), or
- in Terminal: `xattr -dr com.apple.quarantine /Applications/2DO.app`

Homebrew does this for you.

**Updates** arrive inside the app: a quiet check once a day, or **Help →
Check for Updates…**. They're signed, and 2DO checks the signature before
installing. Your store is never touched by an update.

## Claude skill

[`skill/2do/SKILL.md`](skill/2do/SKILL.md) teaches Claude how 2DO's store is
laid out and how to edit it safely: tick tasks, add them, set due dates, add
calendar events, answer "what's overdue?", start a project — while never
writing under an open app or changing an id. Each release also carries it as
`2do-claude-skill.zip`.

- **Claude apps** (claude.ai, Desktop): Settings → Capabilities → Skills →
  upload `2do-claude-skill.zip`.
- **Claude Code**: copy the folder into your skills —
  `cp -R skill/2do ~/.claude/skills/2do`.

Claude needs file access to your store (Claude Code, or a Desktop app with
filesystem tools) to do more than explain.

## What it does (v0.12.0)

- **Projects** — the level above boards, in a switcher at the top of the rail.
  Each project owns a folder in the store with its own content, its own
  progress and its own backups, so it can be handed to someone else on its own.
- **Editable project templates** — `_templates/tasks.json` in the store is the
  skeleton every new project is built from, so changing it changes what a new
  project starts as. Written only when missing (your edits are never
  clobbered), restored by deleting, and shipped in the binary as the fallback.
  Annotated with `_`-prefixed keys the app ignores, so it documents itself for
  hand-editing or a Claude session.
- **Share a project** — writes one `.2do.json` file, and asks whether your
  ticks and notes go with it or just the plan. **Import** reads one back as a
  new project; clashing ids are re-minted, so it can never disturb what you have.
- **Boards in the left rail** — every board with its `done/total`, a percentage
  and a slim progress bar, exactly the readout Aloft gives a volume. Drag to
  reorder. The workspace total sits above the list.
- **A board is a subject** — small enough to hold in your head. A big plan
  becomes a dozen boards, not one list nobody can scroll.
- **Sections inside a board, optional** — a board starts with one *unnamed*
  section, which renders flat with no header. Name a section and the
  collapsible grouping appears, with its own `done/total` count. Add as many as
  a board needs; move them between boards, tasks and all.
- **Per-task** — a checkbox, free-text notes that save as you type, a status
  pill (**Blocked** / **In progress** / **Ready**), ISO-clause chips
  (9001 / 27001 / other) and links out to a chat or a document.
- **Cross-board links** — a link of kind *Task* pointing at `2do://task/<id>`
  is followed **in-app**: it switches board, expands the section, clears the
  filter and scrolls the task into view with a highlight. Boards stay
  subject-contained without losing the threads between them.
- **Calendar** (⌘⇧C, or 📅 at the top of the rail) — a month view of every
  task with a due date across the project's boards, plus **events**: dated
  things that aren't tasks, such as audits, review meetings and external
  deadlines, optionally spanning several days. Overdue open tasks show red,
  done ones struck through. Beside the grid, an agenda lists what is
  **overdue** and what falls in the **next 14 days**. Click a task to jump to
  it on its board; click a day to add an event; ← / → step months. The rail
  entry always shows `N overdue · M this week`.
- **Due dates** — optional, set in the task editor. A task with one shows a
  📅 pill that turns amber inside a week and red when overdue; clicking it
  opens the calendar on that day. Due dates and events also appear in the
  Markdown hand-off.
- **KPI header + progress bar** — Total / Complete / Open / Blocked for the
  board on screen, over a progress bar.
- **The KPI cards are the filter** — click **Blocked** and the board shows the
  blocked tasks; **Complete**, **Open** and **Total tasks** do the same for
  theirs. The active card is ringed in accent, and clicking it again drops back
  to All, so a card reading `0` is never a dead end. The toolbar buttons do the
  same job and stay in sync with the cards.
- **Fold a task to its headline** — a chevron on the left of any task with
  more than a title folds it to one clipped line; the row is the click target,
  not the chevron. A dim `⋯` badge says something is tucked away and names it
  on hover (`📝` when there are notes). Tasks with nothing but a title get no
  chevron, because a control that does nothing is worse than none.
- **Headlines** — one button (⌘⇧H) folds every task on the board so it reads as
  a list of titles, and opens the sections so you can actually see them.
  Press again to unfold. Greyed out when there is nothing to fold.
- **Filter toolbar** — All / Open only / Done only / Blocked, plus **Headlines**
  and **Expand all** (sections open *and* tasks unfolded). **Collapse all**
  joins them only on a board that has *named* sections, since that is the only
  place collapsing a section header means anything — a board with the default
  single unnamed section has nothing to collapse, so the button isn't there.
  The filter, the open board, every collapsed section and every folded task
  are remembered between launches, per project.
- **Full CRUD** — create, edit, reorder and archive boards, sections and tasks;
  edit a task's title, detail, status, clauses and links; drag a task to another
  position or another section.
- **Archive, never delete** — there is no delete anywhere in 2DO. Archiving
  hides an item and leaves it in the store with its ticks and notes intact; the
  **Archived** button in the rail brings everything back into view.
- **Exports** — the notes export in the shape the old board produced (📝), and
  a full Markdown hand-off document of the whole workspace (↧). Both land in
  `exports/` and offer Reveal in Finder.
- **A welcome panel on first run** — shown once on a machine that has never
  opened 2DO, and reopenable from **Help → Welcome to 2DO**. Points the store
  somewhere backed up, sets the theme and text size, and explains the shape of
  the thing in four lines. Escaping out counts as having seen it; a panel that
  returns every launch is nagging, not onboarding.
- **A new install starts empty** — one project, one board, no tasks. What ships
  inside the binary is 898 bytes of scaffolding and nothing else, so handing
  someone the installer hands them an empty app. A test asserts it.
- **Preferences** (⌘,) — one panel, reached from **File → Preferences…**, the
  ⚙ in the header or the footer link. Three sections: **Appearance** (theme,
  light/dark, text size, three font choices), **Themes** (what is on disk) and
  **Store** (where it lives, Reveal, Change…, Validate). Everything it changes
  is recorded in `config.json` beside the store location — so it is
  hand-editable, and a Claude session can set it too.
- **Survives a broken store** — malformed JSON never stops 2DO launching. It
  quarantines the bad file, recovers from the newest good backup, and explains
  itself in a banner. If even the backups are gone it starts empty and says so.
- **Knows when the store changed underneath it** — if something edits the files
  while 2DO is open, the next save stops and asks: reload from disk, or
  overwrite. No silent clobbering in either direction.
- **`2do.lock`** — a cooperative marker so editors and scripts can tell the app
  has the store open. Stale locks from a crash are cleared automatically.
- **Validate** — an integrity check in Preferences, and `./scripts/validate.sh`
  from the shell: JSON parse, required fields, duplicate ids, orphaned progress,
  templates and themes.
- **A menu bar** — File (Preferences, New, Exports, Reveal, Validate), Edit,
  View (Headlines, Expand/Collapse, text size, light/dark, Themes, Reload,
  Archived), Window, Help. Every item
  runs the same code as its in-window button, so the two can't drift.
- **Themes are files** — `_themes/*.json` in the store, one file per theme.
  Ships with **Fascia** (the default) and **Gruvbox Dark**, plus Fathom's 18
  palette themes built in (Solarized, Nord, Dracula, Catppuccin, Graphite,
  Phosphor, Amber, …). See [Themes](#themes).
- **Fathom's theming tools** (Preferences → Themes) — **Import Theme…** takes
  a **base16** scheme (YAML or JSON), a **VS Code colour theme**, or a 2DO /
  Fathom theme file, chosen or pasted. **New Theme…** / **Edit…** opens the
  theme maker: dark and light tabs, a swatch and hex field per colour (Auto
  lets 2DO work it out), contrast ratings on every text colour, the whole
  window as the live preview. **Export…** writes any theme to `exports/` as a
  file someone else can import.
- **Text size** — ⌘+ / ⌘− / ⌘0, or the stepper in Preferences. It scales the
  whole interface, not just the type, so nothing ends up in a box too small
  for it. 70% to 200%, remembered between launches.
- **Fonts** — separate choices for headings, interface and mono, each starting
  from whatever the theme asks for.

### Keyboard

These live on the menu bar, which owns them — there is one handler per action,
not one per way of reaching it.

| Key | Action |
| --- | --- |
| ⌘, | Preferences |
| ⌘N | New task on the current board |
| ⌘E | Export notes |
| ⌘⇧E | Export Markdown |
| ⌘+ / ⌘− / ⌘0 | Bigger / smaller / actual text size |
| ⌘⇧H | Headlines — fold every task to its title |
| ⌘⇧X | Expand all — sections open, tasks unfolded |
| ⌘⇧C | Calendar — deadlines and events |
| ⌘⇧L | Switch light / dark |
| ⌘⇧R | Reveal the store folder |
| ⌘R | Reload from disk |
| ↑ / ↓ | Previous / next board |
| Esc | Close the open dialog |

## Where your data lives

By default:

```
~/Library/Application Support/uk.jrpc.twodo/
  config.json          2DO's own settings — the store location, and appearance

<store>/
  index.json           the project list, and which one was open
  projects/<id>/
    tasks.json         that project's boards → sections → tasks
    state.json         that project's ticks + notes, by stable task id
    backups/           last 20 of each, timestamped
  _templates/          skeletons a new project is built from (editable)
  _themes/             one JSON file per theme (editable)
  exports/             notes exports, Markdown hand-offs, shared projects
  2do.lock             present only while the app is running
```

The folder is shown along the bottom of the window with **Reveal** beside it
and a `default` / `custom` tag saying which it is; **Preferences…** next to it
is where you change it.

`config.json` is small enough to read at a glance and safe to hand-edit:

```json
{
  "store_dir": "/Users/you/Documents/2DO",
  "theme": "nord",
  "mode": "dark",
  "zoom": 1.1,
  "font_ui": "\"Inter\", \"Helvetica Neue\", sans-serif"
}
```

Every key but `store_dir` is optional — leave one out and 2DO uses its
default, which is what a config written by an older version looks like. Unlike
the store, this file is edited while the app is closed and read at launch;
there is no lock on it because it is 2DO's own, not your data.

### Moving the store somewhere you back up

The macOS app-data folder is a bad home for data if your backups follow project
folders instead. **Change…** points the store anywhere you like — everything
except `config.json` moves with it.

`config.json` deliberately stays behind in the app-data folder. The pointer to
the store cannot travel with the store, or there would be nothing left to say
where it went.

Two outcomes, and 2DO tells you which before you commit:

| Destination | What happens |
| --- | --- |
| No store there | Your current store is **copied** across and used from then on. |
| Already has a `tasks.json` | 2DO **adopts** it as-is. It is never overwritten, and nothing is merged. |

**The originals are always left where they are.** Nothing is moved out from
under you and nothing is deleted, so pointing 2DO back is always possible.
**Use default** appears in the footer once you're on a custom folder.

If the configured folder is missing at launch — an unmounted disk, a folder not
yet synced — 2DO falls back to the default and says so in red in the footer,
rather than quietly seeding a fresh board. A silent fallback is
indistinguishable from data loss, and the default folder still holds the copy
left behind by the move.

**Two files, not one, and that is deliberate.** Content and progress are
separate so that rewriting the content can never strand the ticks — the failure
that killed the old board. `state.json` is the file worth backing up and it is
a few KB.

**Why JSON and not SQLite.** One user, one writer, ~90 tasks, no queries.
SQLite would buy nothing here and would cost the one property this rebuild
exists for: a store you can open in any editor, read, and diff. Every write is
a temp file + fsync + atomic rename, so an interrupted write can never leave a
half-written store, and the previous version is copied into `backups/` first.

Both files are plain, pretty-printed JSON and are meant to be edited by hand
when that's easier than clicking — see **[EDITING.md](EDITING.md)** for the
schema, the field reference, the two rules (quit first, validate before
relaunch) and how to recover from `backups/`.

**Task state is keyed by a stable string id** (`book-venue`, `draft-brief`),
never by display number. Retitle a task, reorder it, move it to another board
— its ticks and notes follow. Display numbers (1.6, 8.11, X.4) are derived from
the board's prefix plus position, so references written elsewhere keep
matching.

## Themes

A theme is one JSON file in `<store>/_themes/`. There is no theme code — the
stylesheet declares a palette of CSS custom properties, and a theme file says
what those properties are.

```json
{
  "id": "midnight",
  "name": "Midnight",
  "author": "you",
  "description": "Blue-black, one accent.",
  "fonts": {
    "display": "\"Poppins\", sans-serif",
    "ui": "\"Inter\", \"Helvetica Neue\", sans-serif",
    "mono": "\"Fira Code\", ui-monospace, monospace"
  },
  "dark":  { "panel-2": "#0b0d14", "accent": "#5b8dd9", "ink": "#dfe4f0" },
  "light": { "panel-2": "#eef1f8", "accent": "#2f5fa8", "ink": "#1b2030" }
}
```

Everything is optional except one of `dark` / `light`:

- **Anything you leave out falls back** to the palette compiled into the app,
  so the three-token theme above is a working theme. There is no way to write
  a theme file that leaves 2DO unstyled.
- **`id` and `name` default to the filename**, so `midnight.json` needs
  neither. `id` is what `config.json` records.
- **Token names are the CSS names without the `--`** — `panel-2`, not
  `--panel-2`. Both are accepted; the prefix is stripped.
- **`_`-prefixed keys are ignored**, the same convention `_templates/` uses, so
  a theme can carry its own notes.

The quickest way in is **New Theme…** in Preferences → **Themes**: pick
colours with the window as the preview, and it is saved to `_themes/` for you.
**Import Theme…** does the same from a base16 scheme, a VS Code colour theme
or a theme file. For token-level control, **Duplicate…** copies a theme under a
new name, **Reveal** opens the folder; edit the file, hit **Reload themes**,
and the window changes — no relaunch. `fascia.json` and `gruvbox-dark.json`
are written back if deleted, so they are always available as a reference; a
copy you have edited is never overwritten.

### Palette themes

A theme's `dark` / `light` can also be a short **palette** — the format Fathom
uses — instead of the full token set. `background` and `text` are required;
`window`, `hover`, `text2`, `text3`, `separator`, `accent`, `success`,
`warning`, `danger` and `folder` (2DO's info colour) are optional and worked
out when left out. 2DO derives all 39 tokens from it, and any real token
written alongside wins over what is worked out:

```json
{ "name": "Harbour", "dark": { "background": "#1c2529", "text": "#e0eaed", "accent": "#3fc1c0" } }
```

The 18 themes from Fathom are palettes compiled into the app — not files, so
they don't crowd `_themes/`. A file with the same id (say `nord.json`) replaces
the built-in one. Fathom's Gruvbox is left out, since 2DO's own Gruvbox Dark
covers it; Phosphor and Amber come without Fathom's VT323 font and CRT glow.

### The shipped themes

| Theme | Look |
| --- | --- |
| **Fascia** | The default. Console 2A from the Fascia VST — olive panels, amber accent. Shared with Fathom and Aloft. |
| **Gruvbox Dark** | The retro groove: warm `#282828`, bright-orange highlight, bright-yellow ids, mono headings. Light mode is the official Gruvbox Light companion on cream `#fbf1c7`. Palette by [Pavel Pertsev](https://github.com/morhetz/gruvbox), taken verbatim from `colors/gruvbox.vim`. |
| **Fathom's 18** | Solarized, Nord, Dracula, Catppuccin, Graphite, Midnight Ink, Ember, Evergreen, Phosphor, Amber, Aubergine, Harbour, Obsidian, Dusk, Stone, Overcast, Parchment Dim, Sage Mist — palettes, built in. |

**Plvs Ultra is no longer built in.** It is an importable theme for Plvs Ultra
users: `extras/themes/plvs-ultra.json` (coral red `#FF3E41` on near-black,
Poppins headings over Helvetica Neue). Hand it out and load it with
Preferences → Themes → **Import Theme…** — the same file imports into
**Fathom** too: each mode opens with the short palette Fathom reads, followed
by the exact 2DO tokens, which win in 2DO. **Export…** adds that palette to
any token-only theme, so every exported theme works in both apps. A store that already has
`_themes/plvs-ultra.json` keeps it — it is simply your own theme now, and is
no longer rewritten if deleted.

Fascia and Gruvbox Dark define the same 39 tokens in both modes, which is what makes them
interchangeable — a test asserts it, because a theme missing a token falls back
to the stylesheet mid-palette and that reads as a bug, not a theme. A theme of
your own should do the same; copy one and you get it for free.

### What a theme file may contain

Theme files are meant to be passed around, which makes one that arrives from
elsewhere untrusted input on its way into a stylesheet. The backend filters
every name and value before the frontend ever sees it: names are
`[a-z][a-z0-9-]*`, and values are limited to colours, gradients, lengths and
font stacks. Anything with `url(`, a semicolon, a brace, a comment or an
unbalanced bracket is dropped — and *named*, in Preferences and in
`validate.sh`, because a token that silently does nothing is the worst outcome
for someone editing by hand.

## What ships to someone else

The app is handed out as an installer, so anything compiled into it goes with
it. Three things are, and each is deliberately content-free:

| Baked in | What it is | Why it is safe to ship |
| --- | --- | --- |
| `src-tauri/seed/` | What a **new store** starts as | One project, one empty board, 0 tasks |
| `src-tauri/templates/` | The skeleton a **new project** is built from | Placeholders and field notes only |
| `src-tauri/themes/` | The shipped themes | Colours |

`a_new_store_carries_no_content` fails the build if real content ever creeps
into the seed — it checks the task count and the size. Your own store is never
involved: it lives outside the app and is not part of any build.

## Roadmap (a slice at a time, as needs come up)

- **A task picker for cross-board links** — today you paste `2do://task/<id>`;
  a picker listing every task would be kinder.
- **Owners** — who a task is waiting on. (Due dates and the calendar landed
  in 0.12.0.)
- **Search across boards** — trivial once there are more than a dozen.

## Run it

```bash
./scripts/dev.sh      # native dev window, live reload
./scripts/build.sh    # release .app + .dmg → src-tauri/target/release/bundle/
```

Both wrap `cargo tauri` (needs the Tauri CLI).

### Releasing

```bash
./scripts/release.sh             # universal .app/.dmg + signed update bundle + latest.json → dist/v<VERSION>/
./scripts/release.sh --publish   # …then tag, push the tag and create the GitHub release
./scripts/release.sh --native    # this Mac's architecture only (faster test build)
```

Bump `VERSION`, `src-tauri/Cargo.toml` and `src-tauri/tauri.conf.json`
together (the script refuses a mismatch) and add a `## <version> — <date>`
section to [CHANGELOG.md](CHANGELOG.md): it becomes the release notes and the
in-app update text. Update signing uses `~/.tauri/2do-updater.key`, whose
password is in the login Keychain as `2do-updater-key`; lose the key and
installed copies can no longer update. `--publish` also uploads
`2do-claude-skill.zip` and writes the Homebrew cask
([`packaging/homebrew/2do.rb`](packaging/homebrew/2do.rb), with the new
version and checksum) to the `jarope/homebrew-2do` tap.

## Layout

```
EDITING.md                How to edit the JSON store by hand, safely
src/index.html            Frontend (single file, Fascia-themed, no npm)
src-tauri/src/lib.rs       Backend: load_tasks / load_state / save_task_state /
                           board+section+task CRUD / export_notes / export_markdown /
                           load_prefs+save_prefs / the theme loader / the menu bar
src-tauri/src/main.rs      Entry point
src-tauri/seed/            What a NEW store starts as — one empty board. Compiled
                           into the binary and written to every fresh install,
                           so it must never carry real content (a test checks)
src-tauri/templates/       Project skeletons, copied into <store>/_templates/
src-tauri/themes/          Fascia + Gruvbox Dark (copied into <store>/_themes/),
                           builtin.json — Fathom's palettes, compiled in
extras/themes/             Importable themes kept out of the build —
                           plvs-ultra.json for Plvs Ultra users
skill/2do/                 The Claude skill (SKILL.md)
packaging/homebrew/        The Homebrew cask, kept in step by release.sh
scripts/                   dev.sh, build.sh, release.sh, validate.sh, make-icons.sh
src-tauri/icons/           gemini-svg.svg is the art; the rest is generated
                           by scripts/make-icons.sh
VERSION                    Bump on each feature / fix (with CHANGELOG.md)
```

The crate is named `twodo`, not `2do` — a Rust identifier can't start with a
digit, so `main.rs` calls `twodo_lib::run()`. The product, the window and the
bundle are all still **2DO**.

### The icon

`src-tauri/icons/gemini-svg.svg` is the artwork; everything else in that folder
is generated from it:

```bash
./scripts/make-icons.sh                  # from gemini-svg.svg
./scripts/make-icons.sh path/to/art.svg  # from something else
./scripts/make-icons.sh --flat           # skip the macOS mask
```

It renders twice, because the platforms want different geometry. **macOS does
not mask app icons** — that is an iOS behaviour, and a full-bleed square sits
in the Dock as a hard tile among rounded ones — so the artwork is inset to
Apple's grid: 824×824 with a ~185px corner radius, centred on a 1024 canvas
with a transparent margin. **Windows** tiles and taskbar icons are
edge-to-edge, so `icon.ico` is rebuilt from the flat render afterwards, at
16–256px.

`icon-master.png` is the flat 1024 render, kept as the source of record; a
previous one is moved to `icons/_previous/` rather than overwritten. Needs
`rsvg-convert` (`brew install librsvg`) and Pillow.

## Licence

2DO is free software under the [GNU GPL v3 or later](LICENSE). © 2026 Jason Peel.
