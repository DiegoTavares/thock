# Thock V61 - Web pane: dashboards inside the window

**Status:** Draft
**Owner:** Diego · **Date:** 2026-12-15
**Companion docs:** `VISION.md` §12 (Dashboard output type), `v7-dynamic-routines.md` (links),
`v59-health-routine.md` §10 (the wall around `health/`)

---

## 1. Summary

A Routine's dashboard is a folder of plain HTML in the vault (`weekly/site/index.html` plus
`data.js`). Today a `kind = "browser"` link hands that file to the system browser, because Thock
had no web view. The person leaves the app to see their week, and when the agent changes the
dashboard nothing refreshes.

V61 adds a **web pane**: a centre tab that shows a vault HTML page inside Thock and reloads it
when its files change. The page is the same file, so it still opens in any browser, and an agent
can restyle or extend it without Thock being rebuilt. The first page it shows is the Timeline
Routine's Weekly Dashboard, unchanged.

This is the first of two steps. A health dashboard built on the pane comes next and is not part
of this spec.

## 2. Goals

- **G1: The existing dashboards open in Thock.** No change to `weekly/site/` or
  `lifestyle/site/`, and no change to any `routine.toml` already in a vault.
- **G2: Live.** Saving `index.html`, `data.js` or any file beside them reloads the open pane
  within about a second, whoever wrote it.
- **G3: Nothing leaves the vault.** The page can read the files of its own folder and nothing
  else: no network, no other vault folder, no file outside the vault.
- **G4: Keyboard.** The pane is reachable, scrollable and leavable without the mouse, and Thock's
  own shortcuts never get stuck behind the page.
- **G5: Plain files.** Nothing new is stored. The pane is a view of files that already exist.

## 3. Non-goals

- A health dashboard, a chart library, or any change to what the dashboards draw.
- Pages that call back into Thock (run a skill, open a note). The page is read-only toward the
  app in this version.
- Remote pages. A `browser` link to an `http(s)` URL keeps opening in the system browser.
- Linux and Windows. The web view needs WebKitGTK on X11 and has no Wayland support; on those
  platforms a `browser` link keeps opening in the system browser, as today.
- The phone.

## 4. Design

### 4.1 Which links open in the pane

`LinkKind::Browser` keeps its name and its manifest spelling. What changes is where it opens:

| Target | macOS | Elsewhere |
| --- | --- | --- |
| `.html` / `.htm` file inside the vault | web pane | system browser |
| anything else (a URL, another file type) | system browser | system browser |

Reusing `browser` is deliberate: vaults already hold `routine.toml` copies with that kind, and an
older Thock or the phone reading a synced manifest would not know a new kind.

`thock::OpenLink { routine, link }` therefore opens a dashboard in the pane with no new action.
Two actions are added for the pane itself, both in the `thock` namespace:

- `thock::OpenInBrowser`: hand the page shown in the active web pane to the system browser.
- `thock::ReloadWebPane`: reload it by hand.

### 4.2 The view

`WebPaneView` in `crates/thock/src/web_pane.rs` is a workspace `Item`, opened the way `InboxView`
is: an existing tab for the same file is activated, otherwise the item is added to the active
pane. The tab title is the link's name ("Weekly Dashboard"), falling back to the file name.

The page is drawn by a native `WKWebView`, created with `wry` (`build_as_child` on the GPUI
window's raw handle) and attached as a child of the window. An element in the item's render tree
reports its bounds each frame and the native view is moved to match. The dependency is declared
for macOS only; other targets compile a stub that reports "not supported", which is what routes
the link to the system browser.

A native view is not part of GPUI's scene, so three things need explicit handling:

1. **It must hide when its tab is not shown.** The view is visible only on frames where its
   element was painted. Switching tabs, closing the item, or zooming another pane hides it.
2. **It covers anything GPUI draws over it.** The command palette, a modal or a context menu
   opened over the pane would be hidden behind the page. While the workspace has an active modal,
   the native view is hidden and the pane paints a still placeholder in the theme's background.
   Tooltips and menus anchored inside the pane's own area are avoided by giving the pane no GPUI
   chrome over the page.
3. **It takes the keyboard.** See §4.4.

A page that fails to load (file deleted, unreadable) shows a GPUI empty state naming the file,
not a blank view. A missing dashboard is an empty state, not an error.

### 4.3 What the page may read

The page is not loaded from `file://`. It is served through a custom scheme the pane registers,
`thock-vault://pane/<path inside the page's folder>`, and the handler:

- resolves the path against the **folder that holds the opened HTML file**, refuses anything that
  escapes it after normalisation (`..`, absolute paths, symlinks leading out), and answers 404;
- reads through the project `Fs`, never `std::fs`;
- sends `Content-Security-Policy: default-src 'self' 'unsafe-inline' data: blob:; connect-src 'self'; form-action 'none'`
  so the page can run its own inline script and styles and load its sibling files, and can reach
  nothing on the network.

Navigation is checked as well: a request to leave the scheme is cancelled. An `http(s)` link the
person clicks is opened in the system browser; anything else is dropped. New windows are refused.

Consequence for the wall: a dashboard under `health/` can read `health/site/` and nothing else,
and cannot send what it reads anywhere. This is stricter than today, where the same page runs in
a full browser with network access.

The content of the page is the vault author's or their agent's, but a dashboard may embed data
that came from outside (PR titles, email subjects). The policy above is what makes that safe to
render: a script injected through such data has no network and no file access beyond the folder.

### 4.4 Keyboard

The pane has a `FocusHandle` and the key context `ThockWebPane`.

- Activating the tab focuses the GPUI handle, **not** the page. In this state every Thock
  shortcut works, and the pane handles scrolling itself by sending scroll commands to the page:
  `up`/`down` and `j`/`k` by a line, `pageup`/`pagedown` and `ctrl-u`/`ctrl-d` by half a page,
  `g g` / `shift-g` to the top and bottom. The vim bindings sit under the pane's context gated on
  vim mode, the arrow bindings use the `menu::` actions with `"menu"` in the key context.
- `enter` (`menu::Confirm`) gives the keyboard to the page, for a dashboard with its own
  controls. Clicking the page does the same.
- `escape` inside the page gives the keyboard back to the pane: a small script injected at
  document start reports the key over the web view's message channel. `escape` on the pane's own
  handle returns focus to the editor, as in every Thock pane.
- `cmd-r` in the pane's context runs `thock::ReloadWebPane`.

The injected script does only that: it listens for `Escape`. It is the single thing Thock adds to
a page.

Keymap entries go in `assets/keymaps/default-macos.json` and `vim.json`. `default-linux.json`
gets the same context so the files stay in step, though nothing opens the pane there yet.

### 4.5 Reload

The pane watches the page's folder through the project `Fs`. Any change under it reloads the
page, debounced at 200 ms so a skill that writes `data.js` and `index.html` together causes one
reload. Scroll position is restored after a reload when the document is still at least that tall.

The reload keeps the tab, its focus state and its place in the pane. Reopening the workspace
does not restore web panes in this version; the link reopens them.

## 5. Inherited crates

None should need a change: `gpui::Window` already implements `HasWindowHandle`. If the macOS
attachment needs something `gpui_macos` does not expose, the change goes there and the PR says
why. `wry` and its macOS dependencies are new workspace dependencies.

## 6. Edge cases

- The HTML file is deleted while open: the pane shows the empty state and recovers when the file
  returns.
- The file is renamed or its folder moved: the tab keeps its old path and shows the empty state.
- Two links to the same file: one tab.
- The window moves to a display with another scale factor: bounds are recomputed on the next
  frame.
- A page that never stops loading or loops in script: `thock::ReloadWebPane` and closing the tab
  still work, because neither depends on the page answering.
- A vault opened on Linux: the link opens the system browser, exactly as before V61.

## 7. Tests

- **Routing** (unit): for each of a vault HTML file, a vault non-HTML file, a file outside the
  vault and an `https` URL, the decision between pane and system browser, on a supported and an
  unsupported platform.
- **Scheme handler** (unit, `FakeFs`): serves `index.html` and `data.js` with the right content
  types; refuses `../`, an absolute path, an encoded `%2e%2e`, and a symlink out of the folder;
  every response carries the policy header.
- **Navigation policy** (unit): in-scheme allowed, `https` sent outside, `file:` and everything
  else dropped.
- **Pane keys** (`VisualTestContext` + `simulate_keystrokes`, against a fake page that records
  commands): `j`/`k`/`g g`/`shift-g` and the arrows produce scroll commands; `enter` hands over the
  keyboard; `escape` returns focus to the editor; opening the same link twice yields one tab.
- **Reload** (GPUI test with `FakeFs` and executor timers): two writes inside the debounce window
  cause one reload; deleting the file shows the empty state.

The native view itself is not driven by tests. The pane talks to it through a small trait so the
tests above run against a fake, and the real page is checked by hand: open the Weekly Dashboard,
edit `data.js` in another editor, open the command palette over it, switch tabs, press `escape`.

## 8. Plan

1. `web_pane.rs`: routing decision, scheme handler and navigation policy with their tests.
2. The `Item`, the page trait with a fake, keys and reload with their tests.
3. The `wry` page behind the trait on macOS; stub elsewhere.
4. Wire `LinkKind::Browser` in `routines_panel.rs`; keymaps; the two actions.
5. `VISION.md` §12 entry, added when it ships.

## 9. Decided

- HTML in a web view, not scripts describing GPUI elements (the Herdr approach). The dashboards
  are already HTML, the file still opens without Thock, and the script route would need a second
  copy of GPUI reconciled with the fork.
- `browser` is reused instead of adding a link kind (§4.1).
- macOS first; other platforms keep today's behaviour.
