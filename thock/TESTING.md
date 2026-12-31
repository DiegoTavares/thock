# Testing Thock

One command picks the tests a change needs:

```sh
thock/script/test            # suites for what changed against origin/main, plus uncommitted work
thock/script/test --plan     # only print which suites that is
thock/script/test rust -- backlog::   # one suite, narrowed to one module's tests
thock/script/test --all      # everything (what CI runs on main)
```

CI calls the same script to decide which jobs to start, so a green local run and a green CI run mean
the same thing. The path → suite mapping lives in `suites_for` in that script and nowhere else.

## The suites

| Suite | Covers | Runs | Takes (warm) |
|---|---|---|---|
| `rust` | `crates/thock/`, `crates/thock-bridge/` (the agents bridge library and the `thock-bridge` client, V55) and anything upstream the fork touches | `cargo nextest run -p thock -p thock_bridge` (falls back to `cargo test`) | ~10 s rebuild + 1 s for ~500 tests |
| `app` | `crates/thock_app/`, `crates/cli/`, the bundled keymaps and `default.json`: the app shell's own tests, among them the guard that every keymap binding names a registered action, and the `thock` command's | `cargo nextest run -p thock_app -p cli` (Linux only in CI) | ~1 min rebuild + tests |
| `sync-core` | `crates/thock-sync-core/`: the rules the desk and the phone must agree on | `cargo test -p thock_sync_core` | ~10 s |
| `go-plus` | `thock/services/plus/`: the Plus backend and vault sync API | `go vet` + `go test`, against an embedded Postgres it starts itself | ~30 s |
| `go-releases` | `thock/services/releases/`: the update index and manifest writer | `go vet` + `go test` + `write_manifest_test.py` | seconds |
| `go-budget-guard` | `thock/services/budget-guard/`: the budget circuit breaker | `go vet` + `go test` | seconds |
| `go-site` | `thock/site/`: the site server and download gate | `go vet` + `go test` | seconds |
| `ios` | `thock/ios/`: ThockKit, the phone's whole data layer | `thock/ios/script/test` (`swift test`, on the Mac, no simulator) | ~5 s |
| `integration` | the sync contract end to end: the real desk and phone clients against a real Plus server | `thock/script/integration` (starts the server and a throwaway Postgres) | ~30 s |
| `workflows` | `.github/` and the Thock shell scripts | `thock/script/lint-workflows` (actionlint, zizmor, shellcheck) | seconds |
| `upstream` | `thock/script/upstream-candidates`, the helper behind the `zed-upstream-review` skill | `thock/script/test-upstream-candidates` (a throwaway repo with a fake upstream history; needs only git) | seconds |

`integration` runs when either side of the sync contract changes: `thock/services/plus/`,
`crates/thock-sync-core/`, `crates/thock/src/vault_sync*`, or ThockKit's `Sync*` sources.
`thock/script/integration --serve` just starts the server and prints its URL, for poking at it by hand.

One heavier check is not part of the default loop: `thock/ios/script/smoke` builds the app, launches
it on a simulator and drives a scripted flow (~45 s). Run it after changing anything under
`thock/ios/Thock`, `ThockShare`, `ThockWidgets` or `Shared`. CI runs it on every iPhone change.

## What not to run

The slow loop on this repo has never been the Thock tests; it is building things nobody asked for.

- **Never `cargo test` or `cargo build` without `-p`.** The workspace is all of Zed: hundreds of
  crates, tens of minutes, tens of gigabytes in `target/`.
- **Never `./script/clippy` bare.** It means `--workspace --release` and builds a second artifact
  tree. Lint with `cargo clippy -p thock -p thock_bridge -p thock_sync_core --all-targets -- --deny warnings`; add
  `-p thock_app -p cli` only when `crates/thock_app` or `crates/cli` changed.
- **Don't build the app (`cargo run`, `cargo build -p thock_app`) to check logic.** Write a test. Build
  the app only to look at it, and say so when handing over.
- Go: each module pins a patched toolchain in `go.mod`; the script sets `GOTOOLCHAIN=auto` so `go` fetches
  it. Running `go test` by hand with an older local Go needs the same.

## Before pushing

```sh
cargo fmt --all -- --check
cargo clippy -p thock -p thock_bridge -p thock_sync_core --all-targets -- --deny warnings   # when Rust changed
thock/script/test
```

Formatting and clippy account for most red CI runs in this repo's history, and both are cheaper to
find locally.

## Writing tests that earn their keep

The bugs that reached `main` were rarely logic a unit test covered. They were disagreements between
two parts that each passed their own tests. Prefer the test that crosses the seam:

- **A panel change needs a keyboard test.** Drive the panel with `VisualTestContext` and
  `simulate_keystrokes` (see the tests in `sync_status.rs` and `markdown_conceal.rs`): arrows, `j`/`k`
  under vim mode, the primary action, `escape`. The keymap is part of the feature.
- **A skill that tells the agent to write a file needs a contract test**: parse the exact snippet
  the skill's Markdown prescribes with the Rust type that will read it.
- **The agents bridge is tested at three seams**: the library's rules in `crates/thock-bridge/`
  (filters have fixtures under `fixtures/filters/`), the client binary against a stand-in desk in
  `crates/thock-bridge/tests/` (pair, call, go offline, drain), and the desk's `BridgeService` in
  `crates/thock/src/bridge_service.rs` over a `FakeFs` and a real loopback port. The desk tests
  call `allow_parking()` because the listener is a real thread.
- **A sync rule change needs a fixture** in `crates/thock-sync-core/fixtures/v1`. The Rust and
  Swift runners both read that directory, so one case tests both implementations.
- **A service route needs an auth case** in `thock/services/plus/security_test.go`, which walks the
  route table and expects every non-public route to refuse a missing or foreign credential.
- **Don't pin what a file already states.** A test that hard-codes a Routine's version or a count of
  shipped assets fails on every legitimate change; read the expected value from the manifest.
- In GPUI tests use the executor's timers, never `smol::Timer`.

## By hand: more than one computer

The suites run both ends of V65 (`handover::`, `editor_sync::`, `owner_sync::`), but on one machine
with a stand-in Plus server. Before a release that touches them, run spec `v65-vault-owner.md` §11
between two real computers, ideally a Mac and a Linux one, with a test vault and a paired phone:

First let the owner's port 7558 through its firewall for the other computers, and do the same on the
computer the vault will move to: the owner is the one that is called, so a move reverses who dials.
With `ufw`, for example: `sudo ufw allow from 192.0.2.0/24 to any port 7558 proto tcp`, with your own
network's addresses.

- [ ] **Joining an empty folder** on a computer with another version of Thock makes no second
  versions, and the link from *Connect a computer* on a Mac shows at once.
- [ ] **A closed port.** With the owner's port closed, the other computer's status names the port and
  the firewall, and its changes arrive once it is open.
- [ ] **A move to a new computer.** *Receive a vault* into an empty folder there, *Move vault to*
  here with its link. While it runs, save a note here and send a capture from the phone. Both end
  up on the new owner, and the phone's next note arrives there.
- [ ] **The former owner.** It shows as a computer that edits a copy, its keychain has no vault key,
  Plus credential or sign-in for the vault, and its Thock Agent still answers.
- [ ] **The history.** When the status no longer says that earlier history is on its way, the new
  owner can go back to a day before the move.
- [ ] **A cut.** Move again and take one computer off the network, or quit it, half-way. After both
  are back there is one owner and nothing is missing.
- [ ] **A third computer** that was off during the move finds the new owner by itself.
- [ ] **Back again** with the same action, and once with `thock owner move-to` to a computer that
  runs `thock --headless --receive <empty folder>`.
- [ ] **The agents.** The old address no longer serves them; after `thock-bridge pair` with the new
  owner they work. An agent paired there as *an agent on this computer* can read a health note,
  and one on another computer can't.
- [ ] **A lost owner.** *Keep as own vault* on a copy, with the owner off, gives a vault that follows
  nobody.
- [ ] **A service.** After `thock service install` on the owner, restart that machine and log in
  nowhere. From another computer `thock owner status` there (over SSH) says it is running, and a
  note saved on an editing computer arrives.
- [ ] **Timing.** On the home network a saved note shows on the other computer in about a second,
  and an edit made a week ago on a computer that was off arrives when it is back.

## CI

`.github/workflows/ci.yml` — a `Plan` job maps the pull request's files to suites; each suite is a
job that is skipped when its paths didn't change. `CI` is the single required check: skipped suites
pass, failed or cancelled ones don't. Pushes to `main` run every suite.

macOS minutes cost ten times Linux ones, so the macOS half of the Rust test job (`Test (macos-15)`)
runs on `main` and on pull requests carrying the `needs-mac` label, not on every pull request, and the
`App` job runs on Linux only. Add
the label when a change touches platform code (`crates/gpui_macos`, bundling, anything under
`cfg(target_os = "macos")`); adding it re-runs CI. The `iPhone` and `Sync integration` jobs have no
Linux equivalent and keep running on the pull requests whose paths need them.

`.github/workflows/security.yml` — dependency review on pull requests, gitleaks over the Thock tree
(`thock/gitleaks.toml` holds the allowlist), `govulncheck` and CodeQL for the Go services and the
workflows; also weekly, because advisories arrive without a push.

A failing check is information about the change; don't make it pass by skipping, ignoring or
loosening the test. If the test is wrong, fix the test and say why in the PR.
