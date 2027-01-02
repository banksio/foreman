# Foreman design system

Foreman is a local maintenance tool for administrators, often connected over SSH to a small server. Someone glancing at a phone-sized terminal should be able to tell what needs attention, what will change and which command safely inspects it. This document is the reference for changes to the CLI, installer, and documentation site.

## Information hierarchy

1. Lead with the subject and mode. Put unresolved work, failures and safety warnings first on status screens.
2. Make lists scannable. Use one row per typical resource, stable ordering, a short summary and one relevant inspection command. Reserve full configuration, paths and history for the detail view.
3. State the next useful action. Use a valid example from the displayed rows. When data is missing, distinguish empty, unavailable, disabled and filtered results. Explain what would make a resource appear.
4. Keep routine detail behind `--verbose`. Keep removals, uncertain results, weakened input trust, recovery and deferred work visible by default.
5. Distinguish operator intent, observed state and last recorded results. A paused project remains enrolled. A successful package change says nothing about webhook delivery. Label timestamps on saved observations.

## Vocabulary and colour

Use sentence case for labels and explanations, uppercase column headings, two spaces between columns, right-aligned measurements and binary size units. Translate internal codes to human language. Preserve literal IDs, paths, command names and versions.

| Table heading | Detail label | Argument and source |
| --- | --- | --- |
| STACK ID | Stack ID | `docker stack show <ID>` and `run compose --stack <ID>` use the stack ID |
| SCHEDULE NAME | Schedule name | `schedule show <NAME>` uses the saved name |
| MODULE ID | Module ID | `modules enable <ID>` uses the provider ID |

Use the semantic roles in `src/ui/style.rs`. Colour reinforces a text label. The same output must work in monochrome.

| Role | Appearance | Use |
| --- | --- | --- |
| Bold | Terminal foreground, bold | Headings and identifiers |
| Normal | Terminal foreground | Explanations and measurements |
| Good | Green | Managed, running, healthy, enabled, eligible, completed |
| Info | Cyan | Enrolled in place, discovered, planned, inspection commands |
| Caution | Yellow | Waiting, blocked, drift, busy, warnings |
| Bad | Red | Invalid, failed, recovery required, critical usage |
| Muted | Secondary grey | Paused, skipped, paths, secondary information |

Avoid boxes, decorative icons, animations that require special fonts and background colours that assume a dark theme.

## Layout and terminal behaviour

Measure each output stream separately. Use the terminal's reported width, then a positive `COLUMNS`, then 80. Count visible Unicode cells before applying ANSI styles. Keep grapheme clusters intact.

| Columns | Presentation |
| --- | --- |
| 120 and above | Expand tables with secondary data such as the last stack result |
| 80–119 | Standard table with flexible paths |
| 50–79 | Remove optional columns first, such as directory or next start |
| Below 50 | Labelled values with deliberate line breaks |

When a table cannot fit, fall back to labelled values. Keep identifying values and safety states ahead of optional data. Shorten a path in the middle with one `…`, dividing the remaining cells between the beginning and end, giving the suffix the extra cell. This preserves the mount and the file or project name. Use `--no-truncate` or the detail command for complete paths. Never abbreviate an ID, diagnostic, removal target or executable command. Allow a long copyable command to flow naturally in the terminal.

A repetitive listing such as this obscures the identifier and fills the screen.

```text
paperless  not_enrolled  discovered  Explicit enrollment is required
  /srv/docker/production/services/documents/paperless
  sudo foreman docker stack enroll ...
```

Prefer a table with the command in the detail view.

```text
STACK ID   MODE        HEALTH   STATUS      DIRECTORY
paperless  Unenrolled  Running  Discovered  /srv/docker/…/paperless

foreman docker stack show paperless
```

A narrow terminal can show the same essentials vertically.

```text
STACK ID         paperless
MODE             Unenrolled
HEALTH           Running
STATUS           Discovered
```

## Commands, safety and automation

- Keep commands noninteractive unless the operator explicitly opens a guided walkthrough. Explain arguments, required privileges, defaults, examples and consequences in help. Offer a relevant read-only check before suggesting changes. Suggest `--dry-run` on `run` and `docker stack migrate`.
- Announce previews and effective reboot policy. Show one durable result per phase. Use real progress when available and simple activity text otherwise. Explain waits and retained checkpoints without promising a reboot or successful continuation.
- Send results to stdout, warnings, errors and progress to stderr. Errors identify the outcome, the cause and a useful next step. Never print secrets or interpolate an untrusted value into a shell example without validation and quoting. Suppress unsafe suggestions.
- Strip terminal controls and directional overrides. Keep data on one table line. Honour `--color auto|always|never`, `NO_COLOR`, `FORCE_COLOR`, dumb terminals and `--no-progress`. Under auto, a nonempty NO_COLOR wins over FORCE_COLOR. Explicit CLI colour settings override environment preferences.
- Piped human output keeps complete values with no automatic styling or live updates. A closed pipe must not interrupt maintenance. JSON is the supported automation interface. Preserve schema version, field meanings and exit codes. Never add prose, ANSI or progress to a JSON document.
- Keep installer messages brief. Announce verification before activation and describe the installed version, path and next inspection command. Explain migration effects.

## Stack modes and guided changes

- **STACK ID** always identifies a project. **MODE** names its relationship to Foreman. Use muted Unenrolled, cyan Enrolled for in-place projects and green Managed. Preserve the inclusive `--enrolled` filter. **HEALTH** describes live replicas, **STATUS** describes eligibility and **LAST RESULT** describes a past run. A running container without a Docker health check cannot establish application health.
- Use the shared walk renderer for explicit interactive commands. Number the steps, disclose the paths and downtime, show the effects of each choice and make optional hardening opt-in. Hide resolved configuration and secret contents. Use the exact stack ID for final confirmation. EOF, interruption and a blank confirmation cancel before writes.
- Offer a read-only preview for automation. A saved review plan requires an explicit destination. Revalidate under the maintenance lock after approval. Never prompt in scheduled work, redirected sessions or JSON output. Recovery instructions must distinguish migration rollback from image recovery.

## Adding a command

1. Define the Clap command, help and examples in the command layer. Establish which identifiers a user needs to act on the output.
2. Collect typed observations in the provider. Retain the existing lock, preview and error semantics. Keep layout, ANSI and terminal detection out of the provider.
3. Add a method to `View` under `src/ui/views/`. Use `heading`, `field`, `table` and `Cell` for data. Use `exact` for reviewed commands. Reuse `Terminal` diagnostics and the shared progress renderer. Adapt existing report details in the report view.
4. For example, a new module inventory should use `Cell::new(module.id, Bold)` under `MODULE ID`, translate the selection reason, move dependencies to verbose output, and point users to a valid command accepting that ID. See the modules view and Docker fixtures.
5. Update help, the operator guide and regression tests together. If the convention changes, explain why here and update the examples. Review snapshot diffs as interface changes.

## Website

Use the existing hard-hat mark, system typeface and yellow accent on charcoal or white surfaces. Keep primary actions prominent, secondary links quieter and focus indicators visible. Respect light and dark preferences. Use selectable text for terminal examples, allow horizontal scrolling inside code blocks and tables, and keep commands separate from their output. Start guides with a task and include the expected result and recovery path.

## Review checks

Run the repository checks in [AGENTS.md](AGENTS.md). Cover 40, 60, 80, 100, 120 and 160 columns, plain and forced colour, narrow SSH sessions, redirected output, JSON, verbose and complete paths. Include empty results, failures, long IDs, Unicode paths, terminal controls and invalid input. Check the visual snapshots in the UI tests. Exercise the site on desktop and mobile in both themes, including keyboard navigation. Use sanitised fixtures and disposable machines for privileged integration tests.

## Automatic updates

Use `updates` for navigation and `--category` for scope. Show the literal category ID, provider, scheduling owner and state together. Keep platform-specific engine names and rules in inspection details. Never imply that a running background service has installed updates. Separate next start, last attempt and last successful check.

A handoff starts with the effective system rules. Offer keeping the existing owner, Standard with those selection rules, and separately confirmed Full with a concrete description of additional changes. Show host-time starts, random delay, overlapping jobs, whether a reboot is possible and the exact confirmation token. A preview or saved plan must leave scheduling unchanged. Include the restoration command in the managed view. Always label drift and overdue states in text.

## Interactive setup wizard

`foreman setup` guides initial host onboarding and targeted reconfiguration (`foreman setup host|schedule|updates|docker|notifications`) along an inline vertical timeline rail in normal terminal scrollback (`src/ui/wizard.rs`).

- **Inline scrollback, no alternate screen:** Redraw only the active prompt block (`\x1b[<N>A\r\x1b[J`) and collapse answered steps into two-line summaries (`◇` heading + muted selection). Leaving completed choices in normal scrollback preserves SSH context, works cleanly on phone-sized terminals (40+ columns), and keeps terminal state recoverable via an RAII `termios` guard on `Esc`, `Ctrl+C`, `EOF`, or signal interruption.
- **Accessible markers and ASCII fallback:** Pair colour with distinct glyphs (`●`/`○` radio, `◼`/`◻` checkbox, `◆` active, `◇` completed, `✓` applied, `▲` warning, `■` cancelled) so `--color never` and `NO_COLOR` remain unambiguous. Automatically fall back to pure 7-bit ASCII (`(*)`, `( )`, `[x]`, `[ ]`, `*`, `o`, `+`, `!`, `x`) on `TERM=dumb` or non-UTF-8 locales, and omit ANSI cursor movement entirely on `TERM=dumb`.
- **Modular now-or-later onboarding:** Cover essentials first (reboot policy, maintenance window, watched services, conditional Ubuntu/LUKS/battery safeguards, and recurring schedule). Gate optional subsystems (automatic updates handover, Docker Compose check-only stack enrollment, and HTTPS notifications) behind a *Set up now / Skip for now* choice that surfaces the exact `sudo foreman setup <section>` command in `Next steps`. Print `Next steps` commands outside the `│` rail so operators can copy and paste them directly.
- **Non-disruptive defaults, secret hygiene, and deferred locking:** Default Docker discovery in setup to check-only enrollment (pointing to `sudo foreman docker stack migrate <ID>` for managed cutover). Mask secret URLs during entry and collapse them to a fixed-width hidden token without echoing value or length; store credentials in `0600` files inside a `0700` `/etc/foreman/secrets` directory. Preserve user comments in `config.toml` via `toml_edit`, warn when `/etc/foreman/conf.d/*.toml` overrides a touched table, and acquire `/run/foreman/maintenance.lock` only after final confirmation (`--dry-run` performs zero writes and runs without root).
