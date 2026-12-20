# Thock V61 - Web pane: dashboards inside the window

**Status:** Implemented (2026-12-20): by-hand checks passed on the Weekly Dashboard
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

A `browser` link whose `open` is an `http(s)` address goes straight to the system browser before
any vault path is resolved.

`thock::OpenLink { routine, link }` therefore opens a dashboard in the pane with no new action.
Four actions are added for the pane itself, all in the `thock` namespace:

- `thock::OpenInBrowser`: hand the page shown in the active web pane to the system browser.
- `thock::ReloadWebPane`: reload it by hand.
- `thock::ScrollWebPanePageDown` / `thock::ScrollWebPanePageUp`: scroll half a page (§4.4).

### 4.2 The view

`WebPaneView` in `crates/thock/src/web_pane.rs` is a workspace `Item`, opened the way `InboxView`
is: an existing tab for the same file is activated, otherwise the item is added to the active
pane. The tab title is the link's name ("Weekly Dashboard"), falling back to the file name; the tab
shows the dashboard icon and the file's path as its tooltip. The pane has no toolbar.

The page is drawn by a native `WKWebView`, created with `wry` (`build_as_child` on the GPUI
window's raw handle) and attached as a child of the window, hidden until first placed, with
devtools and back/forward swipe gestures off. An element in the item's render tree moves the native
view to its bounds whenever it is laid out, and inserts a hitbox that blocks the mouse so GPUI
underneath takes no clicks. The pane reaches the native view only through a small `WebPage` trait;
the macOS implementation lives in `web_pane/macos.rs` and installs itself as a page builder global
at init. `wry` and the `objc2` crates it uses are declared for macOS only; elsewhere no builder is
installed, which is what routes the link to the system browser.

A native view is not part of GPUI's scene, so three things need explicit handling:

1. **It must hide when its tab is not shown.** GPUI reuses a pane's cached frame when nothing in
   it changed, so the element is not laid out every frame and "hide unless painted this frame"
   cannot work. Hiding is event-driven instead: the view hides when its tab is deactivated or
   removed, when the item is released, and when the element's bounds fall outside the content
   mask. After any other workspace event, and when the multi-workspace switches its active
   workspace, `check_still_shown` forces a full redraw and hides the page unless that frame placed
   it again.
2. **It covers anything GPUI draws over it.** The command palette, a modal or a context menu
   opened over the pane would be hidden behind the page. When the workspace opens a modal the
   native view is hidden and the pane paints a still placeholder in the theme's editor background;
   a per-frame poll watches for the modal to close, then redraws so the page is placed again.
   Tooltips and menus anchored inside the pane's own area are avoided by giving the pane no GPUI
   chrome over the page.
3. **It takes the keyboard.** See §4.4.

A missing HTML file shows a GPUI empty state naming the file ("index.html isn't there"), not a
blank view: a missing dashboard is an empty state, not an error. A platform without a page builder,
or a web view that fails to build, shows the same empty state with the reason.

### 4.3 What the page may read

The page is not loaded from `file://`. It is served through a custom scheme the pane registers,
`thock-vault://pane/<path inside the page's folder>`, and the handler:

- resolves the path against the **folder that holds the opened HTML file**, refuses anything that
  escapes it after normalisation (`..`, absolute paths, symlinks leading out), and answers 404;
- reads through the project `Fs`, never `std::fs`, answering WebKit's request from a GPUI task;
- sends `Content-Security-Policy: default-src 'self' 'unsafe-inline' data: blob:; connect-src 'self'; form-action 'none'`
  so the page can run its own inline script and styles and load its sibling files, and can reach
  nothing on the network; every response also carries `Cache-Control: no-store` (a reload sees
  the file as it is now) and `X-Content-Type-Options: nosniff`.

Navigation is checked as well: a request to leave the scheme is cancelled. An `http(s)` navigation
is opened in the system browser only when it comes within 2 seconds of a click on the page, so a
page's own script cannot carry what it read out of the vault through the browser; any other
navigation is dropped. New windows are refused, with the same `http(s)` rule applied to their URL.
Clicks reach WebKit, not GPUI, so the pane sees them through a local AppKit event monitor.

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
  `up`/`down` and `j`/`k` by a line (40px), `pageup`/`pagedown` and `ctrl-u`/`ctrl-d` by half a
  page, `g g` / `shift-g` to the top and bottom. The arrows, `g g` and `shift-g` use the `menu::`
  actions with `"menu"` in the key context; `j`/`k` are `vim::MenuSelectNext`/`Previous` in
  `vim.json`. The global keymap binds `pageup`/`pagedown` to `menu::SelectFirst`/`SelectLast`, so
  the half-page scrolls are their own actions, `thock::ScrollWebPanePageDown`/`Up`, bound under
  `ThockWebPane`.
- `enter` (`menu::Confirm`) gives the keyboard to the page, for a dashboard with its own
  controls. Clicking the page does the same natively; GPUI focus moves to the pane's handle so
  its pane activates and leaving it later gives the keyboard back.
- The page gives the keyboard back whenever the pane's handle loses focus, when Thock is clicked
  outside the page, and when the page is hidden.
- `escape` inside the page gives the keyboard back to the pane: a small script injected at
  document start reports the key over the web view's message channel. `escape` on the pane's own
  handle (`menu::Cancel`) returns to the tab that was active when the pane opened, or focuses the
  centre pane when that tab is gone, as `InboxView` does.
- `cmd-r` (`ctrl-r` on Linux) in the pane's context runs `thock::ReloadWebPane`.

The injected script does only that: it listens for `Escape`. It is the single thing Thock adds to
a page.

Keymap entries go in `assets/keymaps/default-macos.json` and `vim.json`. `default-linux.json`
gets the same context so the files stay in step, though nothing opens the pane there yet.

### 4.5 Reload

The pane watches the page's folder through the project `Fs`. Any change under it reloads the
page, debounced at 200 ms so a skill that writes `data.js` and `index.html` together causes one
reload; the debounced task re-checks that the HTML file exists and shows the empty state instead
of reloading when it doesn't. Scroll position is restored after a reload when the document is
still at least that tall. `thock::ReloadWebPane` takes the same path without the debounce.

The reload keeps the tab, its focus state and its place in the pane. Reopening the workspace
does not restore web panes in this version; the link reopens them.

## 5. Inherited crates

None changed: `gpui::Window` already implements `HasWindowHandle`, and everything else the macOS
page needs comes from `wry`, `block2`, `objc2` and `objc2-app-kit`. `wry` (0.57, no default
features, so the Linux web view stack stays out) is the one new workspace dependency; the others
were already in the workspace and are added to `crates/thock` for macOS only.

## 6. Edge cases

- The HTML file is deleted while open: the pane shows the empty state and recovers when the file
  returns. A sibling file that is missing or unreadable answers 404 to the page.
- The file is renamed or its folder moved: the tab keeps its old path and shows the empty state.
- Two links to the same file: one tab.
- The window moves to a display with another scale factor: bounds are recomputed on the next
  frame that lays the pane out.
- A page that never stops loading or loops in script: `thock::ReloadWebPane` and closing the tab
  still work, because neither depends on the page answering.
- A vault opened on Linux: the link opens the system browser, exactly as before V61.

## 7. Known limits

- **Keyboard-activated links don't open.** An `http(s)` link reaches the system browser only within
  2 seconds of a click on the page (§4.3). A link activated from the keyboard inside the page, or
  more than 2 seconds after the last click, is dropped.
- **No cut, copy or paste.** Thock's cut, copy and paste are not forwarded to the web view, so
  they do nothing in the page, even while it has the keyboard.
- **Toasts can be covered.** Only modals hide the page. A toast or notification GPUI draws over
  the pane's area may sit behind the native view.

## 8. Tests

- **Routing** (unit): for each of a vault HTML file, a vault non-HTML file, a file outside the
  vault and an `https` URL, the decision between pane and system browser, on a supported and an
  unsupported platform.
- **Scheme handler** (unit, `FakeFs`): serves `index.html` and `data.js` with the right content
  types; refuses `../`, an absolute path, an encoded `%2e%2e`, and a symlink out of the folder;
  every response carries the policy header.
- **Navigation policy** (unit): in-scheme allowed, `https` sent outside, `file:` and everything
  else dropped.
- **Pane keys** (`VisualTestContext` + `simulate_keystrokes`, against a fake page that records
  commands): `j`/`k`/`g g`/`shift-g`, the arrows, `pageup`/`pagedown` and `ctrl-u`/`ctrl-d`
  produce scroll commands; `enter` hands over the keyboard; an `escape` from the page returns focus
  to the pane; `cmd-r` reloads; `escape` on the pane returns to the note; opening the same link
  twice yields one tab.
- **Click window** (GPUI test): an `https` navigation with no click is dropped; one right after a
  click reaches the system browser.
- **Reload** (GPUI test with `FakeFs` and executor timers): two writes inside the debounce window
  cause one reload; deleting the file shows the empty state.

The native view itself is not driven by tests. The pane talks to it through a small trait so the
tests above run against a fake, and the real page is checked by hand: open the Weekly Dashboard,
edit `data.js` in another editor, open the command palette over it, switch tabs, press `escape`.

## 9. Plan

1. `web_pane.rs`: routing decision, scheme handler and navigation policy with their tests.
2. The `Item`, the page trait with a fake, keys and reload with their tests.
3. The `wry` page behind the trait on macOS; no page builder elsewhere.
4. Wire `LinkKind::Browser` in `routines_panel.rs`; keymaps; the four actions.
5. `VISION.md` §12 entry, added when it ships.

## 10. Decided

- HTML in a web view, not scripts describing GPUI elements (the Herdr approach). The dashboards
  are already HTML, the file still opens without Thock, and the script route would need a second
  copy of GPUI reconciled with the fork.
- `browser` is reused instead of adding a link kind (§4.1).
- macOS first; other platforms keep today's behaviour.
- Hiding the native view is event-driven, not per frame, because GPUI reuses cached pane frames
  (§4.2).
