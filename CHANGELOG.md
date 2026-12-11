# Changelog

What changed in each version of 2DO. The newest is at the top. The release
script uses the section for the version it's building as the release notes
(and the text shown in the in-app update card), so keep each section short
and written for people who use 2DO.

## 0.12.0 — 2026-12-11

The first public release.

- **Calendar** (⌘⇧C, or 📅 at the top of the sidebar): a month view of every
  task with a due date across the project, plus **events** — audits,
  meetings, external deadlines — which can span several days. Overdue tasks
  show red. Beside the month, a list of what's overdue and what's due in the
  next 14 days. Click a task to jump to it; click a day to add an event.
- **Due dates** on tasks, set in the task editor. A 📅 pill on the task turns
  amber inside a week and red when overdue.
- **Themes from Fathom**: 18 more built in (Solarized, Nord, Dracula,
  Catppuccin and others), **Import Theme…** for base16 schemes, VS Code colour
  themes and theme files, and **New Theme…** — a theme maker with the whole
  window as the live preview and contrast ratings on every text colour.
  **Export…** writes a theme file that imports into both 2DO and Fathom.
- **Updates inside the app**: a daily check, or Help → Check for Updates….
  Updates are signed and checked before installing, and never touch your
  tasks.
- macOS only, for Apple Silicon and Intel. Install with Homebrew or from the
  `.dmg`.
- A **Claude skill** (`2do-claude-skill.zip` on each release) so Claude can
  read and edit your 2DO store safely.

## 0.11.0 and earlier

Private builds.
