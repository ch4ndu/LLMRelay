# Compose guidelines

## Screen and content boundaries

The route observes feature state and sends typed intents. Keep the same
[feature owner](MOBILE_ENGINEERING.md#feature-state-and-drafts) when compact
and expanded layouts alternate. Give each content component one job and
pass values and callbacks. Keep focus, scroll and animation local.

Reuse shared Material 3 colors, typography, spacing, controls, dialogs and
status rows. Prefer shared string resources for app copy where configured.
Preserve commands and reviewed text exactly. Explain failures in safe,
user-facing language without raw backend errors. Keep dismissal, recovery
and Back reachable after failed reads and other errors.

## State reads, effects and performance

- Trace one frequent update and one unrelated update. Collect only the
  active branch's data close to its consumer. Read placement-only values
  during layout and paint-only values during drawing.
- Pass a consistent time snapshot to relative labels. Follow the
  [expiry rules](MOBILE_ENGINEERING.md#platform-data-time-and-trust)
  when acting. Prepare filtering, grouping, sorting, indexing, comparisons
  and repeated formatting outside composition.
- Reuse unchanged render data and keep callbacks current. Use `remember`
  for local state or a measured performance need. Check compiler settings
  and actual mutability before adding stability annotations or manual
  memoization. Recomposition counts and debug behavior alone cannot
  establish release performance.
- Key local state and effects by the identity that invalidates them.
  Update callbacks without restarting unrelated work. Tie screen collectors
  and polling to the foreground owner. Dispose observers and stop screen
  work when hidden. Let the session owner manage foreground access checks
  and unresolved receipts independently of screen visibility.

## Lists, navigation and restoration

Use stable keys within each collection and compatible content types.
Make each row independently lazy in large lists. Advance paging by the
server's consumed row count or cursor. Guard against duplicate requests,
results from replaced pages, repeated failures and requests past the last
page, even when filtering hides every row.

Specify what happens on first entry, Back from a child, resume and reset
separately. Restore only valid presentation state. Never infer authority
from displayed content. Follow the [draft retention rules](MOBILE_ENGINEERING.md#feature-state-and-drafts)
for editor state.

## Design, accessibility and previews

- Assign one owner each for safe areas, navigation insets and keyboard
  insets. Check narrow, wide and short layouts, compact rows at large
  text sizes, both themes, keyboard dismissal and platform Back.
- Give each logical control one accessible action and state. Preserve a
  48 dp touch target independent of glyph size. Label icon actions, expose
  selection semantics and preserve child taps inside clickable rows.
- Where previews are available, put Android content previews in
  `androidMain`. Use fixed time and deterministic synthetic data. Previews
  must work without storage, networking or a paired Mac.
