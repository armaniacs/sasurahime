<details{% unless page.lang == 'ja' %} open{% endunless %} markdown="1" data-lang="en" lang="en">
<summary markdown="0"><strong>🇺🇸 English</strong></summary>

<div class="doc-body" markdown="1">

<p class="wip-note">🚧 <strong>Under development</strong>: sasurahime web is still in active development. Screens, flags, and behavior may change between releases without notice. Found something odd? Please tell us on <a href="https://github.com/armaniacs/sasurahime/issues">GitHub Issues</a>.</p>

> **Deprecated:** `sasurahime web` will be removed in a future release — please use the Tauri GUI app or the CLI (`sasurahime scan` / `sasurahime clean`) instead.

**sasurahime web** is a browser UI that mirrors the command-line tool: the same
scan, targets, history, and doctor views, plus charts, a per-app cleanup
breakdown, and policy previews that are easier to show on screen than to print
in a terminal.

It runs only on your machine (`http://127.0.0.1`), needs no account, and sends
nothing anywhere. Cleanup goes through the exact same safety checks as the CLI,
with Trash-first removal by default.

---

## Start

```bash
sasurahime web
```

Your browser opens automatically with a one-time sign-in code in the address.
If the page loses it (reload, bookmark), the page shows how to re-issue it:
just run `sasurahime web` again, or paste the code by hand.

Useful flags:

```bash
sasurahime web --no-open      # don't open the browser (print the address only)
sasurahime web --port 8080    # fixed port (default is an empty one picked by the OS)
sasurahime web --frozen       # read-only mode: browsing and previews work, changes are refused
```

Stop the server with `Ctrl-C` in the terminal.

---

## What you can do

- **Scan** — cached sizes per target with the reclaimable total.
  A stale badge appears while a re-scan runs in the background.
- **Targets** — the full target list with risk labels.
- **History** — past clean runs with totals and a daily chart,
  so you can judge whether your cleanup rhythm is right.
- **Doctor** — paths unreadable without Full Disk Access, with fix guidance.
- **Explore** — which disk locations are managed and which are not.
- **Exports** — download the scan as CSV/JSON or a single-file HTML snapshot
  for sharing. Exports never contain tokens or sign-in codes.

---

## Clean safely from the page

1. Pick a target and run a **dry-run** first — the page shows the preview.
2. Press **confirm** only when you are happy with the preview.
3. Watch the live progress; cancel any time before confirming.

Files go to the macOS Trash by default, same as the CLI.

---

## Selecting cleanup candidates and the per-app breakdown

- Every scan row has a checkbox so it can become a deletion job candidate
  (pruneable rows only).
- The toggle card below the table, "Known app hints の内訳" (Known app hints
  breakdown), expands into a per-app list (Edge, Brave, ...) with sizes,
  running state, and manual commands. Check individual apps to clean only
  their caches.
- Checking an app clears the "hints" row selection, and checking the "hints"
  row (or すべて選択, select all) clears app selections. The two are mutually
  exclusive.
- Selecting a running app shows a warning on the candidate screen: cleaning
  quits the app via osascript before deleting its cache.
- Selected candidates run a dry-run preview first, then a single "confirm and
  delete" runs them sequentially. A failure stops the batch; the remaining
  candidates are shown as not run.
- The "Notes" card below the table shows advisories for areas sasurahime does
  not clean automatically (colima, vm-swap, ...).

**Cleaning from the page is self-safe:** the page knows which browser is
displaying it (Brave, Chrome, Edge, Safari, Firefox) and never cleans
that browser's own caches ― those rows are shown with a badge and cannot
be selected. To clean the browser you are using, open the page from a
different browser, or use the CLI.

---

## Cleanups are recorded the same way, whichever route you use

Real deletions from the web UI — a confirmed job or a delete in the
explore tab — are written to the same on-disk history the CLI records,
so `sasurahime stats` and the history tab count both routes together.
Dry-run previews and failed or cancelled jobs leave no history entry.

---

## Try a policy before saving it

The **policy preview** lets you test unattended-cleanup thresholds
(older-than days, larger-than MB, include-manual) against your real caches
**without saving anything**. When the selection looks right, save it from the
settings tab. Settings edits keep your comments, and conflicting edits from
another tab are rejected with a clear message instead of overwriting.

---

## Privacy and safety notes

- The server listens on `127.0.0.1` only. Other machines cannot reach it,
  and other browser tabs are rejected by origin checks.
- Sign-in is a one-time code plus a token that lives only in the page memory.
  It is never written to disk, history, or exports.
- `--frozen` mode is handy for looking around on sensitive machines:
  every change is refused, previews still work.
- Cleanup uses the exact same safety checks as the CLI
  (protected-path refusal, Trash-first deletion).

---

## Limits

- One cleanup at a time per target; a second attempt is refused while one runs.
- No remote access, no accounts, no background service. Close the terminal
  (or `Ctrl-C`) and the UI is gone.

</div>

</details>
