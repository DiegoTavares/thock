# Thock on iPhone

The phone app of `thock/specs/v33-iphone-companion.md`, first release (J1): the Today canvas (since
V64 the day and the week are one editable document, `thock/specs/v64-phone-note-editor.md`), capture
with destination chips, the journal, clips, plan nudges, receipts, and the entry points outside the
app. It syncs through the contract in `thock/specs/v34-vault-sync-api.md`.

It runs with no backend and no desk: the **practice notebook** on the first screen starts an
in-process implementation of the sync server and a simulated desk, and the app talks to them through
the same client code it uses against the real service.

## Layout

| Path | What |
| --- | --- |
| `ThockKit/` | Swift package with everything that is not a screen. `swift test` runs on the Mac. |
| `ThockKit/Sources/ThockKit/SyncCore/` | The shared rules of the API contract §7–§9, ported to Swift: `heading_key`, `line_hash`, `section_hash`, `apply`, `effect_present`, the envelope, path rules; and the reminder, tag and health grammars (V45, V59). |
| `ThockKit/Sources/ThockKit/Vault/` | Reading notes for display (cards, planner, journal, receipts) and building the writes the phone may make (V33 §14). |
| `ThockKit/Sources/ThockKit/Editor/` | The editor's block and inline model: the subset, opaque blocks, round-tripping. |
| `ThockKit/Sources/ThockKit/Store/` | The SQLite store in the app group: notes, the write queue, rebase, prune, captures. |
| `ThockKit/Sources/ThockKit/Sync/` | Wire models, the HTTP transport, pairing, the sync engine. |
| `ThockKit/Sources/ThockKit/Ask/` | Ask (`thock/specs/v35-phone-ask.md`): the agent's loop, its four tools over the local store, and the prompt. `Prompts/SYSTEM.md` is a copy of the desk's `crates/thock/assets/hosted-agent/SYSTEM.md`; a test fails when they differ. |
| `ThockKit/Sources/ThockKit/Local/` | `LocalBackend` (the contract's routes, in memory), `SimulatedDesk`, the sample vault. |
| `ThockKit/Sources/ThockKit/Watch/` | The watch link (`thock/specs/v48-watch.md` §6): the messages and their dictionary form, the snapshot the phone reads for the watch, the handler that runs a watch request through the phone's own calls, the complication's timeline entries, and the watch's outbox and files. |
| `Thock/` | The SwiftUI app. |
| `ThockShare/` | Share Sheet extension: the clip sheet. |
| `ThockWidgets/` | Today widget (Home and Lock Screen) and the Idea and Journal controls. |
| `Shared/` | Theme, fonts, and code compiled into all three targets. |
| `ThockWatch/` | The Apple Watch app (V48), embedded in the iPhone app: the day screen, capture with dictation, *Remind me*, the outbox. A satellite of the phone: it never holds the vault. |
| `ThockWatchWidgets/` | The watch's complications (Today, Capture) and the watchOS 26 Capture control. |
| `WatchShared/` | The watch's dark palette, its app group container, Petrona and the Capture intent, compiled into the watch app and its complications. |
| `Config/` | Info.plists and the entitlements: the app groups (`group.com.thethock.ios` for the phone, `group.com.thethock.ios.watch` for the watch), and on the phone app only push (`aps-environment`), HealthKit read access and HealthKit background delivery (V59 §11.3). |

`Thock.xcodeproj` uses synchronized folders, so adding a file to a folder adds it to the target.

## Running it

```sh
thock/ios/script/test                        # the data layer, on the Mac
open thock/ios/Thock.xcodeproj               # then run the Thock scheme on a simulator
```

From a terminal:

```sh
cd thock/ios
xcodebuild -project Thock.xcodeproj -scheme Thock -destination 'platform=iOS Simulator,name=iPhone 17 Pro' -derivedDataPath build build
xcrun simctl install booted build/Build/Products/Debug-iphonesimulator/Thock.app
xcrun simctl launch booted com.thethock.ios -thock-practice
```

The watch app builds with the iPhone app (it is embedded), or on its own:

```sh
xcodebuild -project Thock.xcodeproj -scheme ThockWatch -destination 'generic/platform=watchOS Simulator' -derivedDataPath build/watch CODE_SIGNING_ALLOWED=NO build
```

To run it, pick the `ThockWatch` scheme and a watch simulator paired with an iPhone simulator in Xcode.
The watch needs Xcode's watchOS platform (`xcodebuild -downloadPlatform watchOS`), and the iPhone app's
build needs it too now that it embeds the watch app.

`-thock-practice` opens the practice notebook on a fresh install. In the app, the `…` button at the
top right has the practice desk's controls: close the desk (writes wait on the phone), sort the inbox
at the desk (receipts turn to *filed*), add a line from the desk, end Thock Plus (read-only).

Debug builds take a few more launch arguments, for looking at a screen or running a flow without
tapping:

| Argument | Effect |
| --- | --- |
| `-thock-open <idea\|journal\|clip\|ask\|checkin\|receipts\|you\|dock\|calendar\|backlog>` | open that sheet, or the backlog canvas |
| `-thock-day <offset>` | show another day (`-1` is yesterday) |
| `-thock-looks <dark\|light\|system>` | set the appearance |
| `-thock-gate` | ask for Face ID in the practice notebook too |
| `-thock-type "<keys>"` | with `-thock-open idea` (or another capture sheet): type into the capture editor (`\n` return, `\b` backspace, `{B}` `{I}` `{List}` `{Task}` `{Pick}`) and write the Markdown it would save to the app's `tmp/editor-dump.md`. Without `-thock-open`, or with `-thock-open journal`: type into today's note (V64) through the editor's own key handling (`\h` is Cmd-Left, `\w` selects the line's words from its start, `\u` is the bar's Undo, `\e` puts the caret at the end of the visible reminder token; keys go nowhere while the editor has no keyboard), save, and write the note's file to `tmp/editor-dump.md` |
| `-thock-tap-end "<line prefix>"` | with `-thock-type` on today's note: place the caret as a tap 30 pt right of that line (a line that is exactly the prefix first, so `"- [ ] "` reaches an empty task) would: the point is taken from the note as drawn, then focus and UIKit's closest position to the point follow with no layout pass between, as for a finger |
| `-thock-tap-chip "<line prefix>"` | tap that line's reminder chip through the editor's hit test (opens *Reschedule*) |
| `-thock-at "<line prefix>"` | with `-thock-type` on today's note: put the cursor at the end of the first line starting with the prefix first (otherwise at the end of the person's own text) |
| `-thock-script "<steps>"` | run steps separated by `;`: `remind-line:<YYYY-MM-DD HH.MM>:<label prefix>` (Remind me… on a line of today's plan), `capture:<inbox\|today\|backlog>:<text>`, `journal:<text>`, `tick:<label prefix>`, `soon:<label prefix>`, `backlog-move:<label prefix>:<soon\|someday\|today\|top>`, `backlog-tick:<label prefix>`, `backlog-remove:<label prefix>`, `inbox-<today\|backlog\|archive>:<title prefix>`, `capture-photo:<inbox\|today\|backlog>:<text>` (a capture with a drawn picture), `asked:<question>:<answer>` (a finished turn in the Ask thread), `desk-template` (the desk replaces today's note with a desk template's shape: an empty task, a bare time, an agent sub-section), `health-routine` (the desk turns the Health Routine on), `checkin-nothing` (the bedtime notification's *Nothing unusual*), `checkin:<symptom keys>:<exposure keys>` (the check-in sheet saved), `asleep`, `awake`, `triage`, `plan`, `lapse`, `renew` |
| `-thock-watch-script "<steps>"` | send what the watch would, through the watch link's decoder, each request twice with one id: `capture:<today\|inbox\|backlog\|reminder>:<text>` (a reminder rings tomorrow at `tomorrow_at`), `tick:<label prefix>` |

## Testing

```sh
thock/ios/script/test     # ThockKit unit tests, on the Mac (~1 s of tests, ~25 s with a cold build)
thock/ios/script/smoke    # the app on a simulator (~45 s cold, ~11 s with THOCK_SMOKE_SKIP_BUILD=1)
```

| Layer | Covers |
| --- | --- |
| `script/test` (`swift test` in `ThockKit/`) | The contract fixtures, hashes and envelope vectors; pairing links, path rules, envelope tampering; the store's queue, rebase, prune and captures; the editor's block and inline round-trips; the phone's writes; sync against the in-process server and over loopback HTTP. |
| `script/smoke` | Builds the `Thock` scheme for an available iPhone simulator, installs it fresh and launches it with `-thock-practice -thock-script …`: a today capture, an inbox capture and a journal entry must reach the phone's store and the practice desk; then the backlog's moves (to Someday, a tick, to today) must land in `backlog.md` and today's note on both. Then the inbox swipes (to today, archive) must move the notes to `archives/inbox/` with their triage-log lines on both. Then, with the Health Routine turned on at the practice desk, the notification's *Nothing unusual* and then the check-in sheet's answer must write and replace today's `## Health` on both. Then the watch's requests (`-thock-watch-script`), each sent twice, must land once on both. Then a capture with a picture must keep the bytes in the phone's `blobs`, link them from the note on both, and be acked. The `ThockWatch` scheme is built for a generic watchOS simulator in the same run. Then `-thock-open idea -thock-type …` must save the expected Markdown. Then typing into today's note (`-thock-type`, `-thock-at`) must land as Markdown on the phone and at the practice desk: a heading then a task (no `**`), `18 gym` under the planner (`- [ ] 18:00 gym`), a line between two planner lines, a stamped journal entry from the dock, and words typed into an empty task and after a bare time on a desk template. |

`script/smoke` picks a booted iPhone, else the one on the newest iOS runtime; `THOCK_SIMULATOR=<udid or
name>` chooses. It needs Xcode and a simulator runtime but no signing identity: simulator builds sign to
run locally. Tests that pin a known bug use `XCTExpectFailure`, which is strict: fixing the bug turns the
test red until the expectation is removed.

## Against a real backend

The welcome screen scans the desk's QR, or takes the pairing link pasted (the simulator has no
camera). The link is the contract's `thock://pair?v=1&code=…&key=…&backend=…`, and it can be opened
from a terminal too:

```sh
xcrun simctl openurl booted 'thock://pair?v=1&code=K7MP-4QZX&key=<43 chars>&backend=http%3A%2F%2Flocalhost%3A8080'
```

Cleartext HTTP is allowed for local addresses only.

## Fixtures

`ThockKit/Tests/ThockKitTests/Fixtures/v1/` holds phone-authored cases in the contract's §9.2 format
(`make_fixtures.py` regenerates them; expected texts are written by hand, only hashes are computed).
`envelope.json` was produced by an independent implementation (Go, `x/crypto/chacha20poly1305`). When
`crates/thock-sync-core/fixtures/v1` exists in the checkout, the same test runner runs those too.

`CONTRACT-NOTES.md` lists where the frozen contract was ambiguous or contradicts itself, what this
port does in each case, and what should be settled before the desk implements the same rules.
