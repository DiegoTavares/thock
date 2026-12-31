# Thock V65 - One owner, and other computers that edit a copy

**Status:** Implemented (2026-12-31), not shipped: built and reviewed, by-hand checks between two
real computers still to do. §16 records what is decided and what is still open.
**Owner:** Diego · **Date:** 2026-12-30
**Companion docs:** `v34-vault-sync.md` (the phone's sync, which this spec leaves as it is; its
§4.4 "the vault is the record, the server is a cache" stays true with *the owner* in place of
*the desk*, and its §16 #10 names the second computer this spec adds), `v34-vault-sync-api.md`
(the wire contract with the Plus server; this spec adds one route and one kind of
credential to it, §7.7 and §7.8, and reuses its
small-write rules of §8), `v2-invisible-git.md` (history), `v55-agents-bridge.md` (the agents
server, whose pairing pattern §7.2 follows), `v59-health-routine.md` §10 (the wall, and who is
not behind it), `v15-unified-gmail-sync.md`, `v8-calendar-sync.md`, `v31-readwise-sync.md` (jobs
that must run in one place)

---

## 1. Summary

Today a vault lives on one computer, the desk. The desk is the only device that publishes files
to the phone, applies what the phone wrote, keeps history, talks to Gmail and Calendar, and
serves the person's other agents. All of that stops when the desk is closed, and nothing in
Thock says what happens when the same vault is opened on a second computer.

V65 names the desk's part **the owner** and makes it a role one computer holds at a time. It adds
a second kind of computer, **an editing computer**, which keeps a full local copy of the vault
and edits it like any local folder. The two computers talk to each other directly, over an
encrypted connection the editing computer opens to the owner. A saved file reaches the other
side in about a second on a home network (a target, not a measurement). When the editing
computer cannot reach the owner, its changes stay in its folder and are sent when it can.

When a change from an editing computer meets a file the owner has changed meanwhile, the owner
keeps its own file and saves the other version beside it as a second note. There is no lock and
no merge engine. Nothing is dropped.

Only the owner talks to the Plus server, and only for the phone, exactly as the desk does today.
An editing computer needs no Plus account and never holds the vault key or the account's Plus
credential. If the person wants the Thock Agent on it, the owner gives it a credential that is
good for the agent and nothing else (§7.8). The owner can run without a screen, so an always-on
computer at home can hold the
vault while a laptop travels. Ownership moves from one computer to another in one action. A
vault with one computer and a phone needs no new setup and behaves exactly as today.

## 2. Goals & success criteria

- **G1: One owner.** At any moment one computer applies changes, publishes to the phone and
  runs the owner's jobs (§9.1). Every other computer sends its changes to that one.
- **G2: An editing computer feels local.** Its vault is a normal folder. Opening, editing,
  searching, running a ritual or an agent there works as today, with or without a network.
- **G3: Saving feels immediate on the other side.** While the two computers are connected, a
  saved note is on the other one in about a second on a home network. This is the target the
  steps test against with a local connection; it is not a measured figure.
- **G4: Offline edits wait, then arrive.** Changes made while the owner is out of reach stay in
  the editing computer's folder and are sent, newest content per file, when it is found again.
- **G5: No edit is silently lost.** A change that cannot be applied cleanly becomes a second
  file next to the note, on every computer, with the owner's version left untouched.
- **G6: Everything is on the owner.** Every file in the vault folder is on the owner's disk,
  whatever its format or size. Agents running on the owner read and edit all of it, with no wall
  and no limit on what they may write.
- **G7: The owner needs no screen.** The same app runs as a background service.
- **G8: Ownership moves safely.** A handover is one action, checks that the new owner has
  everything, carries the history with it, and can be reversed by the same action.
- **G9: Nothing new for one computer and a phone.** No migration, no prompt, no behaviour
  change until a second computer is connected.
- **G10: The phone is untouched.** No phone release. The Plus server stores and sees exactly
  what it does today.
- **G11: A work computer holds as little as possible.** An editing computer has its copy of the
  files and one secret that lets it talk to the owner, plus, only if the person allows it, a
  credential that can use the Thock Agent and nothing else. It can be disconnected and its copy
  deleted in one action, and the spec says plainly what that cannot reach (§12).

## 3. Non-goals

- **Two owners, or no owner.** Every vault has exactly one.
- **Merging two versions of a file.** No three-way merge, no line-level reconciliation between
  computers. The one exception is replaying small writes whose intent is recorded, which the
  shared rules already do (§8.4).
- **Locks.** §8.5 says why.
- **Syncing computers through the Plus server.** §15 #1 says why it was rejected. An editing
  computer away from home reaches the owner over a private network the person set up, or waits.
  §14.7 notes what a later server fallback would need.
- **Finding the owner by itself across networks.** The editing computer tries the names and
  addresses it was given. No relay, no hole punching, no discovery service.
- **Keeping chosen folders off one computer.** An editing computer gets the whole vault (§16 #4).
- **Shared history.** The owner's history is the record. An editing computer keeps its own local
  history of its copy.
- **Running the owner's jobs on an editing computer** as a fallback while the owner is away.
- **Windows.** The app does not ship there.

## 4. Core concepts

### 4.1 Three kinds of device

| Device | Holds | Talks to |
| --- | --- | --- |
| Owner | the vault, its history, the vault key and Plus credential (if the person has Plus), the connectors' sign-ins | editing computers, directly; the Plus server, for the phone |
| Editing computer | a full copy it edits, one device secret, and an agent credential if allowed (§7.8) | the owner; the Plus server for the Thock Agent only |
| Phone (unchanged) | the text and pictures it holds today | the Plus server only |

### 4.2 The owner is the record

What is on the owner's disk is the vault. An editing computer's copy can be deleted and fetched
again. An editing computer never overwrites the owner. It proposes a change, and the owner
decides with one fixed rule (§8.2) and answers at once.

### 4.3 A change is a comparison, not a log

An editing computer does not record edits as they happen. It remembers, for each file, the
content hash of the last version it knew to be safe on the owner (the file's **base**). A file
whose content differs from its base is **changed**. What it sends is the file's current content
and its base. So an edit made with Thock closed, by another editor or by an agent in a terminal,
is found the same way as one made in Thock, and a week of offline edits to one note is one
change.

### 4.4 A second version, not a conflict dialog

When the owner cannot apply a change cleanly it writes the incoming content to a new file beside
the note:

```
daily/2026-12-30.md
daily/2026-12-30 (second version, work-laptop, 2026-12-30 14.05).md
```

The second file is an ordinary note. It reaches every device, opens in any editor, and is tidied
by hand: copy what is wanted into the note, delete the second file. Thock lists second versions
that exist (§9.4) and never nags about them.

### 4.5 The owner dials nobody

The editing computer opens the connection, always. A laptop, a work laptop in particular, may
refuse incoming connections, and an always-on owner is the one with a stable place on the
network. Once the connection is open both sides send on it: the editing computer its changes,
the owner its results and its own changes as they happen. Nobody polls.

## 5. Architecture

```
┌─────────────────────────────┐   files, as today    ┌──────────────┐        ┌───────┐
│ Owner                       │─────────────────────▶│ Plus server  │───────▶│ Phone │
│ the vault, history          │◀──── small writes ───│ (unchanged)  │◀───────│       │
│ decides every change        │                      └──────────────┘        └───────┘
│ connectors, agents server   │
│ windowed or as a service    │◀═══ one encrypted connection, opened by the editing computer ═══╗
└─────────────────────────────┘     changes and results one way, changes the other              ║
                                                                          ┌─────────────────────╨───────┐
                                                                          │ Editing computer            │
                                                                          │ full copy, edited locally   │
                                                                          │ its own local history       │
                                                                          └─────────────────────────────┘
```

| Piece | Where | Role |
| --- | --- | --- |
| The rules | `crates/thock-sync-core` | The owner's decision, the editing computer's base rule and the second version's name as pure functions, with fixtures. |
| The connection | `crates/thock/src/computer_link.rs` (new) | Listener, identity, pairing, framing, reconnecting, file transfer. |
| Owner side | `crates/thock/src/vault_sync.rs` | Keeps the index of every file, applies changes, makes second versions, gates the owner's jobs, hands ownership over. |
| Editing side | `crates/thock/src/vault_sync.rs` | Joins a vault, takes the owner's changes, compares, sends. Removes the copy. |
| Running without a screen | `crates/thock_app` | A way to start the app with no window, and a place for secrets when no keychain is unlocked. |
| Agents on the owner | `crates/thock/src/bridge_service.rs`, `crates/thock-bridge` | The agents server runs on the owner only. An agent on the owner's own machine is not behind the wall. |
| Plus server | `thock/services/plus` | Replacing the account's credential (§7.7), and agent credentials (§7.8). |

## 6. Files and state

All of it is inside `.thock/sync/`, which is never synced to anything.

### 6.1 On the owner

- `computers.toml`: the listener's port and extra addresses (§7.1), and one entry per editing
  computer: name, the SHA-256 of its device secret, when it was connected, when it last called,
  whether it may use the Thock Agent and the id of the agent credential it was given (§7.8).
- `index.json`: for every file in the vault folder outside the excluded folders (§7.5), its
  content hash, size and **change number**. The change number is one counter for the vault that
  goes up by one each time any file changes on the owner, whoever changed it. A deleted file
  keeps a row marked as deleted. The file also holds the vault's id and the **owner epoch**, a
  number that goes up by one at every handover.
- `changes.log`: one short line per change number, holding its **check value**: a hash of the
  previous number's check value, the path, the content hash and the number. The first value is
  random, made when the index is built from nothing. So a check value stands for the whole
  sequence of changes up to its number, and two owners' records agree on it only if they hold
  the same sequence (§8.7). Lines older than the oldest position any connected computer has
  reported are dropped after 90 days. Its first line repeats the vault's id and the owner
  epoch, and names the number and check value the lines start after, so an owner that loses
  `index.json` alone keeps its id and its numbers and its computers are not strangers to it.
- `applied.jsonl`: what the owner did in the last 30 days with changes that arrived. For each
  small write (from the phone, or one the owner's own jobs record, §8.4): the path, the file's
  hash before and after, and the write. For each change from an editing computer: its id, the
  path, the sender, the base and content hashes, the outcome, and the path of the second
  version if one was made or updated. A line is written and flushed to disk before the file it
  describes is changed. A picture's line leaves out the picture's bytes. The decision of §8.2
  reads this log.
- `partial/`: the received part of a file whose transfer was interrupted, by content hash,
  deleted after seven days (looked at when the vault opens and once a day). Together these parts
  may take 10 GB per vault: when a transfer begins and there is more, the oldest are deleted,
  except those that a transfer is using and, of the others, the newest above 1 MB. Losing one
  costs only sending it again.
- `.thock/history/`: the record of the vault's past, as today.

The listener's private key, the vault key, the Plus credential and the connectors' sign-ins are
kept in the keychain, or where §9.6 says. None is ever in the vault folder.

### 6.2 On an editing computer

- `state.json` gains: `role: editor`; the vault's id and the owner epoch it last saw; the
  owner's name, public-key fingerprint and addresses; the change number it has taken everything
  up to and that number's check value; and per path the **base**, the change number the base
  accounts for, any row it has put aside (§8.1), a refusal, whether the owner has yet to confirm
  the base (§8.7), and the id, time, base and content hash of a change that was sent and not
  yet answered. The time is kept because it names a second version, so a repeat must carry the
  same one.
- `copy`: a file that marks the folder as a copy, for when `state.json` can't be read (§9.1). It
  is written before the `state.json` that makes the folder a copy, when the vault is joined and
  when an owner steps down, and deleted after the one that makes this computer the owner or the
  copy a vault of its own. An owner and a vault of one computer never have it, and nothing sends
  it anywhere.
- `partial/`, as on the owner.
- `.thock/history/`: a local history of this copy.

Its device secret is in the keychain, and so is its agent credential when it has one, under
an entry of its own, not the one the Plus credential uses. It holds no vault key and no Plus
credential.

## 7. The connection

### 7.1 A listener of its own

The owner listens on one TCP port (7558 unless `computers.toml` says otherwise), only while at
least one editing computer is connected to the vault or a link is waiting to be used. A vault
with no second computer listens on nothing. It listens on every IPv4 network the computer is on
and drops callers whose address is not on a home or private network (or this computer's own),
unless `bind` in `computers.toml` names another address to listen on; a computer that waits for
a vault (§11.1) does the same.

**The other computers must be able to reach that port.** A firewall on the owner has to accept
incoming connections on it from them; Thock can't open one. A move reverses who dials: the new
owner may only ever have dialled out before, so its firewall is tried for the first time when the
former owner calls it. §7.3 says what the status shows then. Nothing is lost meanwhile. The move
itself doesn't check this. A computer that edits a copy has no listener to try, and a call to a
port where nobody listens can go unanswered on a computer that would let real calls in (a Mac in
stealth mode).

A `computers.toml` that can't be read when the vault opens is never replaced, because the
computers in it and the name of the listener's key would be lost with it. The status says so,
nothing can be connected until the file is corrected or deleted, and it is read again every
minute.

This is a new listener, not a new route on the agents server of V55, for four reasons. That
server answers one plain-HTTP request per connection and can never send first, where this needs
a long-lived connection both sides write to. It runs only while the Agents Routine is on, and
syncing computers must not depend on a Routine. Its clients are agents allowed two appends and
walled reads, and a computer that may replace any file should not share their token list or
their code path. And it sends its token in the clear on the local network (V55 §16), which is
not acceptable for whole files. What is reused is its pattern, which people already know: a
one-time code shown on one computer and typed on the other, a secret kept as a hash, and
disconnecting by name.

### 7.2 Encrypted, and both ends proven

- **The owner has an identity.** The first time a computer is connected, the owner makes a key
  pair and a self-signed certificate for this vault. The connection is TLS 1.3 (`rustls`, which
  the workspace already has). The editing computer accepts exactly one server key, the one whose
  SHA-256 fingerprint it was given, and checks no name and no certificate authority. The
  fingerprint is of the public key, not of the certificate, so only the key has to be kept and
  the certificate can be made again from it. The handshake's signature is still checked, so a
  copy of the certificate without its key proves nothing. Sessions are never resumed. So the
  owner's address can change freely, and nobody else on the network can pose as the owner.
- **The editing computer has a secret.** 32 random bytes the owner mints at pairing. It is sent
  inside the encrypted connection as the first message; the owner keeps only its hash.
- **Pairing** exchanges, through a link the person carries from one screen to the other: the
  owner's name, its port, its addresses (§7.3), the key fingerprint and a one-time code good for
  ten minutes.

  ```
  thock://computer?v=1&name=home-server&port=7558&a=home-server.local&a=192.0.2.10&fp=<64 hex>&code=<32 hex>
  ```

  The link is shown as text to paste, never as a QR code. The editing computer connects, checks
  the fingerprint, sends the code and its own name, and receives its device secret and the
  vault's id. The code works once. Someone who sees the link in those ten minutes and can reach
  the owner could join in the person's place; this is the trust the phone's pairing link already
  asks for.
- Before a connection has proven itself it gets five seconds and 1 KB of messages (8 KB on the
  wire, which the handshake needs), as the agents server gives an unpaired peer (V55 §9.6), and
  five wrong codes or secrets from one address close the listener to that address for a minute.
  The same wrong secret counts once, so a computer that was disconnected goes on hearing why.
  At most 64 unproven callers are held at once, and 16 from one address.

### 7.3 Finding the owner

The editing computer keeps a list of the owner's names and addresses: those in the link (the
owner's `.local` name and its current address; the owner doesn't check first that the name can
be found, which can take a Mac longer than a person waits for a link, and since all are tried at
once a name that isn't found costs nothing), any the person adds on either computer
(`thock::AddOwnerAddress`, for a name on a private network such as a VPN the person runs), and
the current list the owner sends each time a connection opens. It tries all of them at once,
with every address a name stands for (32 at most), and keeps the first that proves the owner's
key.
Identity is the key, never the address, so a wrong or stale address can only fail.

It tries when the app opens, when the network changes, when a file is saved, and otherwise with
a pause that grows from one second to one minute. When nothing answers, the status says
*home-server not found; your changes are kept here* and offers the action above. When an address
was found but nobody answered there, it names the port: *home-server hasn't answered on port 7558
since 14:44: check that it is on and that its firewall lets this computer in; your changes are kept
here*. A computer that is off, one on another network and one behind a firewall look the same from
here, so the sentence claims none of them.

### 7.4 Messages

One connection carries framed messages both ways (WebSocket binary frames inside the TLS
stream; `async-tungstenite` is already in the workspace). Every message is a small JSON header,
and file content follows in frames of at most 256 KB.

| From | Message | Meaning |
| --- | --- | --- |
| editing computer | `hello {protocol, secret, vault_id, epoch, have_through, check}` | who I am, the change number I have everything up to, and its check value |
| owner | `welcome {epoch, name, addresses, head, continues}` or `refused {code, sentence}` | `continues` is true when the owner's own check value for `have_through` equals the one sent (§8.7) |
| owner | `row {path, hash, size, number, check, content?}` | a file as it now is on the owner. Sent for everything after `have_through`, then live as files change. Content up to 256 KB rides along; larger content is fetched. |
| owner | `caught_up {number}` | every row up to here has been sent |
| editing computer | `get {id, path, hash, from}` | send me that content, starting at this byte |
| editing computer | `put {id, path, base_hash, content_hash, size, made_at}` then content | make the file at `path` have this content (§8.2) |
| editing computer | `delete {id, path, base_hash}` | remove the file at `path` |
| owner | `send_from {id, offset}` | I already hold this much of that content; `offset = size` means send nothing |
| owner | `result {id, outcome, second_version?, number}` | what became of a `put` or `delete`: `applied`, `noop`, `created`, `kept_both`, `refused` (with a sentence) or `busy` |
| either | `ping` / `pong` | every 20 s when idle; 60 s of silence ends the connection |

Pairing has its own first message, `pair {protocol, code, name}`, answered by
`paired {secret, vault_id, name}` (the name is the one the owner listed the computer under) or
`refused`; that connection then ends. Content travels as `content {id, from, size}` frames
that name their transfer, so `get` carries an `id` too. `content_gone {id}` says the content
asked for is no longer there, and `stop_content {id}` that the receiver wants no more of it. A
`row` has no `deleted` field: a row without a hash is a deleted file. A `put`'s content is sent
only after the owner's `send_from`. One frame is a two-byte header length, a header of at most
32 KB, and the content.

Also `forget_me` (§9.2), which the owner honours only for the computer whose secret opened the
connection and answers with `forgotten` once that is written down (a connection that ends
without it proves nothing), `reconciled {second_versions}`, which an editing computer sends when it has
finished §8.7 so the owner's status can say what happened, and the handover's messages (§11). A rename is a `delete` and a `put`,
and the `put` costs no bytes because the owner already holds that content.

`protocol` is 1. An owner refuses a number it does not know with a sentence naming which
computer to update. Unknown fields in a header are ignored, so fields can be added without
raising it.

A connection also ends when one frame isn't taken for 60 s, whatever arrives from the other
side, and when what the other side asked for and hasn't been answered passes 256 MB, counted as
the size of each request and 1 KB. Rows don't count. Received content waits for the disk in
memory up to 4 MB, over all transfers of a connection. Whatever still waits to be sent when a
connection ends is dropped with it. The connection of a computer that asked to be forgotten is
cut off after 10 s if it hasn't ended by itself.

### 7.5 What travels, and how large files stay out of the way

Every file in the vault folder travels, whatever its extension and size, except `.thock/sync/`,
`.thock/history/`, `.thock/cache/`, and a `.git/` folder at any depth, so no computer can write
into a repository kept inside the vault. A disk that ignores case may take a look-alike letter
for the plain one, so a name directly inside `.thock/` that is not plain ASCII does not travel
either. Symbolic links are not followed and do not travel. There is no per-file limit: nothing is stored
on a server, and content is streamed from disk to disk, never held whole in memory (§16 #3).
The receiving computer checks free space first and refuses a file that will not fit, with a
sentence.

- Content is checked against its hash, and the temporary file it was written to against its
  length, when the last frame arrives. The file is moved into place only then.
- **Small before large.** Each direction has two lines: messages and files up to 1 MB, and
  larger files. One large transfer runs at a time per direction, and its sender puts every
  waiting small message ahead of the next large frame. So a note saved during a video's
  transfer waits for one frame, at most 256 KB.
- **An interrupted transfer resumes.** The receiver keeps what it got in `partial/` and names
  the offset (`get … from`, `send_from`). A file that changed meanwhile has a new hash, so the
  stale part is simply never asked for again. A file that has grown or shrunk by the time it is
  sent counts as gone, like one that was deleted, and the connection goes on.
- On first joining, notes are fetched before everything else, smallest first. The vault's
  `config.toml` is put in place after them: with it the folder becomes a vault, and the app
  would create today's note beside the owner's before that note had arrived.

### 7.6 When things go wrong

| Event | What happens |
| --- | --- |
| The connection drops (lid closed, network change, owner restarted) | Each side forgets the connection and nothing else. The editing computer dials again (§7.3), says where it is with `hello`, receives every row since, and sends every file that is changed (§8.1). |
| A `result` is lost | The editing computer still holds the change as sent and unanswered. On reconnect it sends the same `put` again with the same id. The owner's rule finds it already done (§8.2, "applied twice is applied once") and answers with the same outcome. |
| The owner crashes between changing a file and updating its index | On start the owner compares its folder with `index.json`, as the desk already compares on open (V34 §10.2), and gives every difference a new change number. |
| The power is cut on either computer | A record must not be ahead of its note, or the older text would pass for a new edit. So a changed file is flushed to the disk, with its name in its folder, before its change is recorded, whoever wrote it: sync, a person in an editor, an agent. On the owner that is before the line in `changes.log`; on the editing computer before a change is remembered as sent, and before the base moves to a file that sync put in place. Three cases are not covered. The owner's first record of a whole vault flushes none of the files it finds. And where a file already equals the owner's row, because the same text was written on both computers, the base moves without a flush. And when a person or an agent made or deleted a folder, the folder's own name in the one above is not flushed: after a power cut a deleted folder can be back, and its notes return on every computer as new files. A volume that has no way to flush is taken as it is. |
| The owner can't write a change (a full disk, a folder that is read-only) | The change is answered `busy` with the reason and stays on the editing computer, which sends it again. The owner's status row shows the reason until that file's change is answered, or the editing computer has not tried it for five to ten minutes. |
| The owner can't record a change of a file (a full disk, a failed flush) | The other computers don't hear of it yet. The status row says so until that very file is recorded or gone, whatever becomes of others. The owner looks at the whole folder again every thirty seconds until then, and otherwise every five minutes. |
| The owner's index is lost and rebuilt | The rebuilt record starts from a new random check value, so `welcome` says `continues: false` whatever the numbers are. The editing computer reconciles (§8.7). |
| The owner was restored from a backup, with or without its index | Its record no longer holds the changes the editing computer saw after the backup was made, so the check value for `have_through` is missing or different: `continues: false`, and the editing computer reconciles (§8.7). This holds even when the restored owner's numbers have since passed `have_through`. If the editing computer had seen nothing since the backup, the values agree and nothing needs doing. |
| The editing computer was restored from a backup | Its files, bases and position are all older and agree with each other. The owner's record continues from that position, so it receives every row since, like a laptop back from a long sleep. |
| The laptop was asleep for a week | The same as a dropped connection. One `put` per changed file, with the base from before. |
| The owner is busy with a long transfer to another computer | Transfers to different computers do not wait for each other. |
| The owner refuses the connection (unknown computer, another vault, a Thock too old) | Only a person can change that answer, so the editing computer goes straight to the one-minute pause. "Not ready yet" is retried with the growing pause. |
| A key can't be read from the keychain (it is still locked) | The status says so and it is read again after a minute. A key that is missing is not looked for again by itself. |

### 7.7 On the Plus server: replacing the credential

Today the Plus server accepts any computer that presents the account's Plus credential as the
desk (`resolvePrincipal` in `thock/services/plus/vault.go`), and a desk whose record is behind
adopts the server's version number and uploads its own content. After a handover the former
owner still has that credential in its keychain, or in a backup of it, or an old app there
simply keeps using it.

**`POST /v1/credential/rotate`** (the Plus credential) with `{"new_credential_hash": "…"}`
replaces the account's credential with one the caller made (32 random bytes behind the usual
`tpk_` prefix) and whose hash it sends. Calling it again with the same hash changes nothing,
which after the first call means presenting the new credential: the old one is already
refused. So the caller saves the new credential before rotating, and after a lost answer
tries the new one first. Rotating to the hash the caller already has also changes nothing,
and is how an app asks whether the server knows the route (an older server answers `404`). A
hash that another credential of any kind already has is refused (`409`). The
old credential stops working in that instant, on every route, for every app version: an old app
on the former owner gets the `401` it would get for any unknown credential, publishes nothing
and acknowledges nothing.

The new owner calls it as part of accepting a handover (§11.1). It adds no role and no table, and
is inert until an app calls it.

What no server can close: a complete clone of the owner (a restored machine image with its
keychain) is the owner as far as any credential can tell. That exists today and is unchanged.

### 7.8 On the Plus server: a credential for the Thock Agent only

The Thock Agent (the hosted agent) works today like this: the app reads `GET /v1/entitlement`
with the Plus credential, and the answer carries a key for the model gateway, capped at the
account's allowance (`entitlementResponse.Gateway` in `thock/services/plus/main.go`). The phone
already has a second such key of its own, reached with its own credential, and the allowance
is one pool summed over both (V35, migration `0003`, `allowanceLoop`). This adds a third kind,
one per editing computer that is allowed it.

**An agent credential** (`tpa_…`) belongs to the account and is kept in a table of its own,
`agent_credentials` (id, user, name, credential hash, its gateway key, when made). Because it
is not in the table the Plus credential or the phone's credential is looked up in, every
existing route answers it with the `401` of an unknown credential, in every version of the
server's code paths and whatever app presents it: publishing, the phone's queue, pairing,
reset, rotation, disconnecting Plus, deleting the vault. It opens exactly two routes.

| Route | Who | Does |
| --- | --- | --- |
| `POST /v1/agent-credentials {"name"}` | the Plus credential | Makes one and returns it once, with its id. |
| `GET /v1/agent-credentials` | the Plus credential | Lists them: id, name, when made, when last used. |
| `DELETE /v1/agent-credentials/{id}` | the Plus credential | Ends it and its gateway key at once. |
| `GET /v1/entitlement` | also an agent credential | The same answer as today with that credential's own gateway key, made on first use as the phone's is, and without the `vault` part. |
| `DELETE /v1/agent-credentials/me` | an agent credential | Ends itself. |

- **One allowance.** The allowance loop sums the spend of every key of the account and
  switches them off and on together, as it does for the desk's and the phone's today. The loop
  runs when any device of the account reads the entitlement. Between two runs each key's own
  cap at the gateway is one full allowance, as the phone's is today, so the worst case while
  nothing reads the entitlement is one allowance per key, not one in all. An account may hold
  at most 16 agent credentials.
- **Ending the account ends them.** Disconnecting Plus or an admin revoke ends every agent
  credential and its key with the rest (`revokeUser`), so an owner that disconnects Plus forgets
  their ids and makes new ones for the allowed computers when Plus is connected again. Until then
  nothing is tried and nothing is shown as a problem.
  After that an agent credential gets the
  refusal a revoked account gets (`403`), on its own removal too, so *Remove this copy* reads
  `401` and `403` alike as "already ended".
- **A lapsed vault** does not stop them, as it does not stop the owner's own Thock Agent today.
- **Rotation (§7.7) does not touch them.** They belong to the account, not to the owner, so a
  handover leaves each computer's Thock Agent working.

**How an editing computer gets one.** There is no sign-in to Plus that a person could do on a
second computer: an account is made once, from an invite code, and its credential lives on the
owner. So the owner asks for the agent credential and hands it over. On the owner, the person
allows a computer to use the Thock Agent (§9.2). The owner calls the first route with that
computer's name and sends the credential over the direct connection the next time the computer
is connected. From then on the computer talks to the Plus server and the gateway by itself, so
the Thock Agent works there away from the owner too.

Three messages carry this on the direct connection: `agent_credential {id, credential}` from
the owner, only to the computer it was made for; `have_agent_credential {id}` back, after which
the owner deletes its own copy; and `agent_credential_ended` from the owner when it is turned
off. Until the acknowledgement the owner keeps the credential in its keychain, never in the
vault. A name is not unique within an account, so after a lost answer the owner ends only a
credential of that name that is newer than those it saw before asking. An end that the server
could not carry out is tried again until it has. The computer keeps its credential under an
entry named for the vault, and a credential the server refuses is deleted there.

**What someone who took it from the laptop could do:** use the Thock Agent on the person's
account until the month's allowance is spent or the owner ends the credential, and read the
plan's name and the balance. They could not read, change or delete anything of the vault,
reach the phone, change the account, or become the owner.

## 8. How changes move

### 8.1 On an editing computer

For each path the computer keeps a **base**: the hash of the content it last knew to be safe on
the owner. A file is **unchanged here** when its content equals its base and no editor holds
unsaved text for it (§8.6). Otherwise it is **changed here**.

```
a row arrives (live, or after a hello answered with continues: true):
    unchanged here, nothing sent and unanswered → replace the file through §8.6;
                                                  base = the row's hash
    otherwise                                   → leave the file; put the row aside

a file changes here (seen by the file watcher after 200 ms of quiet; and by a full
comparison on open, on connect, and once a minute):
    nothing sent and unanswered for the path → put (or delete) with base_hash = the base
    something is                             → nothing yet; one change per path at a time

a result arrives:
    applied, noop, created, kept_both → base = the hash of the content that was sent
    refused                           → base and file stay; the file is listed as "could not
                                        be sent" with the owner's sentence, and is not
                                        retried until it changes
    busy                              → nothing waits for the path; the next comparison sends
                                        what the file holds then
    then: apply the rule for a row to the row put aside, if any; and if the file is still
    changed here, send it.

the connection drops:
    changes sent and unanswered are sent again, same id, after the next hello.
```

Seven things the outline above leaves out, each needed for "nothing can be lost":

- **A file that cannot be read now is not a missing file.** Nothing is decided about a path
  that cannot be read, is a symbolic link, or lies in a folder that cannot be listed: no
  `delete` is sent for it and it is not replaced.
- **After `busy` nothing waits for the path.** The next comparison sends whatever the file holds
  by then with the same base. The same content goes out as the same change, with its id and its
  time, because the owner may have written it before it answered `busy`. This holds only while
  the file keeps that content and the base stays where it was. Once either has changed, the next
  change is a new one, even if it brings the same content back.

- **Catching up is all or nothing.** The rows sent after a `hello` name only the latest change
  of each file. So until `caught_up` arrives the rows are held, nothing is replaced, nothing is
  sent, and the position this computer will report next time does not move. A catch-up that is
  cut off starts again from the old position. Changes sent earlier and never answered are sent
  again after `caught_up`.
- **The base moves after the file.** "base = the row's hash" happens once the file has been
  replaced, never before: a base ahead of its file, and a crash, would send the old text as an
  edit of the new one.
- **A row can be overtaken by a result.** After `applied`, `noop` or `created`, a row put aside
  whose number is below the result's is dropped; it shows the file as it was before the change.
- **A row that already matches the file** moves the base and nothing else.
- **A change sent again after the file moved on.** The same id is sent. The owner answers from
  the header alone when it can (rules 1 to 3). If it asks for the content and the file no
  longer holds it, the change is given up and the present content is sent from the same base.

What this does in the cases that matter:

- **Ten minutes of typing, nobody else.** Each save goes out with the previous save as base,
  because the result of each arrives long before the next save. If two saves fall closer
  together than a reply, the second waits for the first's result and then goes out with the
  first as base. No second version, however many saves.
- **A week offline.** One `put` per changed file, newest content, base from before.
- **A real collision.** The owner kept its own text and put what was sent in a second version.
  The base becomes the hash of what was sent. If the file here still holds exactly that, it is
  unchanged here, so the owner's row replaces it, the second version arrives as a file, and a
  notice says "home-server also changed this note; your version is beside it". If the person
  went on typing, the next save goes out with what was sent as base, and the owner puts it into
  the same second version (§8.2 rule 5), not a new one. When typing stops, the file here equals
  the last content sent and is replaced as above.
- **A new file** has no base and is sent with `base_hash: null`. **A file the owner deleted**
  while it was changed here is sent with its old base and comes back (§8.2 rule 6).
- **A `delete` the owner did not carry out** (the file had changed there) is answered `noop`
  with the file's row, and the file returns.
- **A repeated `put` whose file has changed on the owner since** is answered with the file's row
  too. The file may be back at the content it had before the change, which the owner recorded
  long ago, and then no other row would come.

**Why nothing can be lost here.** This computer replaces a file's content in one situation only:
the content equals the base and no editor holds unsaved text. And the base is only ever one of
two things. Either it is a version the owner sent, which this computer took. Or it is content
this computer sent and the owner answered with an outcome other than `refused` or `busy`, and by
§8.2 such content is on the owner as the note, as text that recorded small writes were applied
on top of, or as a second version. So what is replaced is always already on the owner. Content
that is not yet there (changed since the last send, unsaved in an editor, refused, unanswered)
never equals the base and is never replaced.

The first half of that rests on one condition: the owner still holds what it held when this
computer last heard from it, and has only added to it. A crash, a deleted index or a restored
backup can break that. The check value in `hello` tests the condition every time a connection
opens, before any row is acted on, and §8.7 says what happens when it fails.

### 8.2 On the owner

One task on the owner changes vault files for sync, one change at a time: a batch of the phone's
writes, a `put` from a computer, a `delete`. `current` is the file on the owner's disk, read
through §8.6. "Recorded" means in `applied.jsonl` (§6.1). For a `put` the first rule that
matches decides:

| # | When | Result |
| --- | --- | --- |
| 1 | `current` equals the content sent | `noop` |
| 2 | a recorded chain of small writes leads from the content sent to `current`, and the sender did not take those writes out itself (below) | `noop`: it was applied before and small writes have been added since |
| 3 | this same change (same sender and id) is recorded with a second version that holds the content sent; or `base_hash` equals the content sent and a recorded second version of this path holds it | `noop` |
| 4 | `current` equals `base_hash`; or there is no file and `base_hash` is `null` | the file becomes the content → `applied` |
| 5 | a recorded second version of this path exists and holds exactly `base_hash` | that second version becomes the content → `kept_both`. This is the sender going on typing after a collision. |
| 6 | there is no file and `base_hash` is not `null` (deleted here meanwhile) | the file is created with the content → `created`. An edit outlives a delete. |
| 7 | a recorded chain of small writes leads from `base_hash` (or from "no file" when it is `null`) to `current` | the file becomes the content with those small writes applied to it again (§8.4) → `applied` |
| 8 | anything else | `current` stays; the content is written as a new second version (§8.3) → `kept_both` |

For `delete`: `current` equals `base_hash` → removed, `applied`. No file → `noop`. Anything else
(changed here meanwhile) → the file stays, `noop`, and its row goes back with the result.

**Rules 2 and 3 are narrow on purpose.** Both exist so that a change that arrives twice is
applied once, and read more widely each could drop an edit. Rule 2: the phone adds a line, the
editing computer takes it, and the person deletes that line there. The content sent then has a
recorded chain to `current`, yet it is a new edit. So when a chain also leads from the content
sent to `base_hash`, the sender started from those writes and took them out, and rule 2 matches
only through small writes recorded after this same change was first recorded. Rule 3: a person
tidies by copying a second version's text over the note and deleting the second file. Answering
`noop` to the first and carrying out the second would lose the text. So rule 3 matches a repeat
of the same change, or a sender that made no edit of its own; any other change whose content
equals a second version goes on to the later rules. Both need the change's id in the log
(§6.1).

The owner then gives each changed file a new change number, sends the row of every file the
change touched to every connected computer, the sender included, and only then answers the
sender. Rows go out in number order. The `number` in a result is that of the row of the
change's own path, never the second version's. It publishes to the Plus server what it
publishes today.

A change that arrives again gets the answer it got the first time, with the same second
version; nothing is written. A `delete` that arrives again finds no file and is `noop`; if the
same text was written there again since by a recorded small write, the file stays.

The owner does not check paths in these rules. Before deciding, it refuses a path that leaves
the vault folder, lies in a folder of §7.5, or lies in the agents server's state (§9.7).

**History.** Before the first change it applies from a computer that has sent nothing for five
minutes, the owner takes a checkpoint, as it does before a batch from the phone.

**Applied twice is applied once.** A lost reply or a crash makes the same `put` arrive again.
Rule 1 catches a plain apply. Rule 2 catches an apply that re-applied small writes, because
those were recorded with the content sent as their start. Rule 3 catches a second version
already written. Rule 5 run twice finds the second version holding the content sent, which is
rule 3. Because the log line is written before the file, a crash between the two leaves a line
whose file is missing or old; rules 3 and 5 check the file itself, not only the line, and fall
through to the rule that writes it.

**Why nothing is lost here.** The owner's text is replaced only by rule 4 and rule 7. In rule 4
the sender started from exactly this text, so the content sent is that text plus the person's
own edit. In rule 7 the only differences are small writes, and each is applied again by rules
that keep both sides when a line no longer matches (contract §8.2). Rule 5 replaces a second
version with the same sender's later text, which started from it. Every other case leaves the
owner's text alone and adds a file.

The decision is a pure function in `thock_sync_core` over the change, the hash of `current`,
the hash of the content sent, and two lookups into the log (is there a chain between two
hashes; which second version of this path holds a hash). It is fixed by fixtures.

Whole-file replacement of a note is allowed here by the vault I/O rule because the person asked
for exactly this edit, on their other computer.

### 8.3 The second version's name

`<stem> (second version, <device name>, <YYYY-MM-DD HH.MM>).<extension>`, in the same folder.
The device name is the owner's record of the sender, reduced to letters, digits, spaces and
hyphens. The time is the change's `made_at` in UTC. Both come from the change, so applying it
twice finds the same file with the same content and does nothing. If a different file already
has that name, ` 2`, ` 3`… is added before the closing bracket. The device name is cut to 40
characters, an empty one reads `computer`, and the stem is cut so the whole name fits in 255
bytes. What follows the last dot is an extension only up to 32 bytes; a longer one is part of the
stem. After a thousand names that are all taken the change is `refused`, with a sentence.

### 8.4 The phone, the owner's jobs, and a laptop that has been away

With an always-on owner, the likeliest collision is not two computers. It is something adding a
few lines to a note on the owner while the same note is being edited on the laptop: the phone
capturing into today's note, the agents server appending a line (V55), or the owner's calendar
and mail jobs rewriting their section of the daily note. With a laptop that has been away for
days this is close to certain for the daily notes it touched.

The owner avoids a second version in these cases with rules it already has (§8.2 rule 7). It
looks in `applied.jsonl` for a chain of small writes that leads from the change's `base_hash` to
the hash of `current`. If the chain exists and is unbroken, every difference between the base
and `current` is a small write whose intent is known. The owner takes the content sent, applies
those small writes to it again in order with the shared rules (contract §8), recording each
step, and that is the file. A `replace_section` that no longer fits its section is skipped when
the next replacement of the same section was made on top of it, because that one holds all of
it. One that is not skipped and does not fit leaves a marked copy, also when an older marked copy
there starts with the same line: only when all its lines are there does it count as done. Without
the skipping, a week of updates applied over a section the sender also edited would leave
one marked copy per update; with it there is one, the newest. Two replacements that started
from the same text are two edits, and both are applied. This is the phone's rebase (contract §8.4) run by the owner. It is
deterministic and adds no merge logic.

For the chain to exist, three kinds of edit are recorded as small writes:

- the phone's writes, which already are small writes;
- the agents server's two appends, as `append`;
- an edit one of the owner's jobs makes to a section of a note, as `append` or
  `replace_section`. A job whose edit is not one of those two is an ordinary edit, and breaks
  the chain.

So what a returning laptop and a week of phone captures look like, for one note both touched:
one note, holding the laptop's text with each capture added where the capture's own rule puts
it. A capture whose target line the laptop removed is kept at the end of its section, as the
shared rules already do for the phone. The same holds while connected: a calendar update that
lands on the owner while the note has unsaved text on the laptop is applied again on top of the
laptop's next save.

A second version appears when the chain is broken: the owner's file was also edited by hand or
by an agent working in the folder, or the base is older than the log's 30 days. The same log
serves the next save too. The sender's base is then the content it sent, the owner holds that
content with the small writes added, and the chain between the two is the recorded
re-application, so rule 2 or rule 7 applies again.

§16 #2 asks whether rule 7 ships in the first release. Rules 1 to 6 and 8, and the log they
need, are not optional.

### 8.5 Why no lock

A lock helps only while its holder and the owner can talk. The requirement is that an editing
computer keeps working when it cannot reach the owner, and there it cannot take a lock, so its
edit can still collide and the second-version rule is needed anyway. A lock also has a failure
of its own: a laptop that closes its lid while holding one either blocks the note everywhere
until it returns, or the lock expires and the laptop goes on editing a note it no longer holds.
So a lock adds a second mechanism without removing the first. V65 has the one that always works.

### 8.6 Unsaved text in an open editor

The rules above compare files. A note that is open with unsaved changes is not what is on disk,
and the app's behaviour there today is not safe enough:

- When a file changes on disk under a clean editor, the editor reloads it. Under an editor with
  unsaved text it does not; the editor is marked as conflicting, autosave skips it
  (`can_autosave`, `crates/workspace/src/item.rs`), and the next explicit save asks whether to
  overwrite (`crates/workspace/src/pane.rs`).
- Sync writes straight to disk without looking at editors (`fs.atomic_write` in
  `vault_sync.rs`). So today, a phone write that lands under unsaved text and is then
  overwritten from that prompt is gone, although it was acknowledged.
- The mail and calendar services already do this correctly: they wait for a pause in typing and
  change the note through its editor (`gmail_service.rs`, the typing guard).

The rule, for every file sync changes on any computer, the phone's small writes included:

1. **Sync never changes a file that has unsaved text.** Every replacement goes through one
   function that runs on the foreground thread and, in one uninterrupted step, checks that the
   path has no editor with unsaved text and that the content is still the expected one, and
   then makes the change: through the editor when one is open, so the editor shows the new text
   as saved, and on disk otherwise. No keystroke can fall between the check and the change. If
   the check fails, nothing is written and the caller treats the file as busy. A text file
   nobody has open (up to 8 MB) is opened without a window for the length of the change, so a
   person who opens it at that moment gets the text that is being written, not the old one.
   What is typed while the disk is being written stays in the editor as unsaved text on top of
   the new content.
2. **On an editing computer, unsaved text counts as changed here** (§8.1). The owner's row is
   put aside. When the person saves, the file differs from its base and is sent with the old
   base, and the owner decides. Nothing is saved on the person's behalf.
3. **On an owner with a window,** a change for a busy file waits for a pause in typing (two
   quiet seconds, for up to thirty), then the app saves the note as its autosave would, and
   decides §8.2 against the saved text. Changes to other files are not held up. If the person
   is still typing after thirty seconds, a `put` is answered `busy` and a phone batch waits for
   the next round, and the status row says which note is waited on. An owner without a window
   has no editors and never waits.

What stays outside Thock's reach: another program that has the same file open. Thock replaces
files by rename, so such a program sees a change on disk and applies its own rule.

### 8.7 When the owner's record does not continue

`welcome` says `continues: false` when the owner cannot show that its record runs on from what
this editing computer last saw: the index was lost and rebuilt, or the owner was restored from
a backup (§7.6). Then a file here that equals its base may be newer than what the owner now
holds, and the ordinary rule for a row would replace newer text with older.

So the editing computer **reconciles**, and while it does it replaces nothing:

1. It receives the owner's row for every file, and compares each with its own file by hash.
2. Equal: the base becomes that hash. Nothing moves.
3. Different, or the owner has no such file: the file here is sent as a `put` with the base
   this computer holds, whether or not it was changed here. The owner decides by §8.2. Where
   the owner's file is what this computer started from, the change is applied. Where it is
   not, the owner keeps its file and this computer's content becomes a second version.
4. A file the owner has and this computer does not is fetched, unless this computer holds a
   base for the path, which means it deleted the file; then a `delete` is sent, and the owner
   carries it out only if its file is the one that was deleted.
5. When every `put` and `delete` has its result, the bases are content the owner has just
   confirmed holding. The computer stores the owner's current position and check value, and
   the ordinary rules of §8.1 take over. Only then can the owner's row replace a file here,
   and by then that file's content is on the owner as the note or as a second version. A
   `refused` result confirms nothing: that file stays protected until the owner accepts
   something for it, without holding up the rest. Until reconciling has finished, `hello`
   sends an empty check value, so one that is cut short starts over.

What this costs: after a restore, each note that was changed between the backup and the
restore ends up as the owner's older text with the newer text beside it as a second version,
unless the owner's copy was untouched since the version the editing computer started from, in
which case the newer text is simply applied. A file deleted on the owner in that window comes
back. Nothing newer is overwritten, on either computer. The owner's status and the editing
computer's both say once, in a sentence, that the owner's files were restored or rebuilt and
how many second versions that made.

A restored owner also meets the Plus server with an older record. That is the desk's existing
behaviour for a restored desk (V34 §10.2) and is not changed here.

## 9. The app

### 9.1 Which jobs are the owner's

One function, `vault_role(project, cx)`, answers `Solo` (no second computer, today's
behaviour), `Owner` or `Editor`. Everything below asks it. `Solo` and `Owner` run everything;
`Editor` runs the right-hand column only.

| Owner only | Every computer |
| --- | --- |
| publishing to the Plus server and applying the phone's writes (`vault_sync.rs`) | sending its changes and taking the owner's (§8.1) |
| Gmail, Calendar, Tasks and Readwise sync (`gmail_service.rs`, `calendar_service.rs`, `tasks_google.rs`, `readwise_service.rs`), archive on triage and auto-archive (`inbox_auto_archive.rs`) | reading what those wrote |
| keeping the reminders index and reminder ids (`reminder_service.rs`) | showing reminders and notifying on this screen (`reminder_notifier.rs`) |
| writing the health timeline and the dashboard's data (`health_timeline.rs`) | the health and energy prompts on this screen, whose answer is an ordinary edit |
| the agents server (`bridge_service.rs`) | the Agent panel with the person's own agents, terminal agents and rituals, which edit this computer's copy |
| the history of record (`history.rs`) | a local history of this copy |
| making and updating the files the app ships when a vault opens: Routines, core skills, the agents' command files, the guide (`reconcile_vault`) | the links to `AGENTS.md`, which don't travel (§7.5) |

On an editing computer each owner-only job shows one line where its status is today: *Runs on
home-server*. Its sign-in actions say the same instead of opening a browser. A job never runs
on a guess: the role is what `state.json` says, and it changes only through joining, a handover
or removing the copy. A copy whose `state.json` is damaged runs nothing and syncs nothing, and its
status says so: it could otherwise take itself for the owner. That is so on a former owner too,
and the mark of §6.2 is what tells such a copy from an owner, whose damaged `state.json` is made
anew. That file reaches the disk, not
only its cache, before anything goes on from it. In a vault that is being moved, neither side
keeps the reminders index until the move is over, and a new owner starts from the records of what
was archived and imported that came with the vault.

The shipped files are the owner's job because the two computers can have different versions of
Thock: made on a copy as well, before the owner's had arrived, each would be sent as a new file and
become a second version. A copy gets them like any other file, so they are as new as the owner's
Thock. A computer that becomes the owner brings them up to date then. What the person does on a
copy, such as adding a Routine, is an ordinary edit. So is a file that differs in a folder that
already held the vault (§9.2): it is still sent.

Creating today's note on open (`today_note.rs`) stays on every computer: two computers that
both create it from the same template send the same content, which the owner answers with
`noop`.

### 9.2 Connecting and joining

- **`thock::ConnectComputer`** (owner or solo): "Shows a link to paste into Thock on another
  computer of yours, so this vault can be edited there too." Makes the owner's identity if
  there is none, opens the listener, shows the link as text. Mirrors `connect_phone.rs`. A
  checkbox, off by default, reads "This
  computer may use the Thock Agent on your Plus allowance" (§7.8); it is shown only with Plus
  connected, and can be changed later with `thock::AllowThockAgent` (`thock owner allow-agent
  <name>` and `revoke-agent <name>` without a screen). Turning it off ends the credential on
  the server at once. Allowing a computer that already has one replaces it, since the owner can't
  see that a credential no longer works.
- **`thock::JoinVault`** (any computer): "Brings a vault you keep on another computer onto this
  one. Paste the link that computer shows." Asks for the link and a folder. The folder is empty,
  or already holds this vault (its `state.json` names the same vault id); any other folder is
  refused. In a folder that already holds the vault, bases are kept and every file that differs
  is sent as a change, so nothing in it is overwritten.
- **`thock::AddOwnerAddress`** (either computer): "Adds a name or address where this vault's
  owner can be reached, for example on a private network." (§7.3)
- **`thock::DisconnectComputer`** (owner): a picker over the editing computers; asks first.
  That computer's secret stops working, and its agent credential is ended on the server. Its
  copy stays on it as an ordinary folder; the owner
  cannot delete files on another computer, and the confirmation says so.
- **`thock::RemoveThisCopy`** (editing computer): "Stops keeping this vault on this computer
  and deletes it from here. Your vault on <owner> is not affected." Refuses while changes are
  waiting unless the person confirms losing them by name; then tells the owner to forget this
  computer when it can be reached. It looks at the folder once more: if something changed in the
  meantime the folder and both secrets stay, so the change can still reach the owner. Then it
  ends its agent credential on the server by itself (§7.8), so that does not wait for the owner,
  and deletes the sync state, the local history, the folder and both secrets, and with them what
  a move that was cut short left in the keychain. Every file it names can be reached with the keyboard.
- **`thock::KeepAsOwnVault`** (editing computer): "Stops following <owner> and keeps this copy
  as a vault of its own." For a lost owner (§11.3). Asks first, says what it does not do, and names the files whose newest
  version never arrived here.
- All are in the command palette with no new chord. Each modal has its own key context with
  `menu` (`ThockConnectComputerModal`, `ThockJoinVaultModal`), `j`/`k` under vim in
  `assets/keymaps/vim.json`, and `escape` returns focus to where it was.

### 9.3 Status

The sync popover gains a short list of this vault's computers, with *owner* beside one. On an
editing computer the row for this computer reads *up to date*, *sending 3 changes*, or
*home-server not found since yesterday; 3 changes are kept here* (or that it hasn't answered on its
port, §7.3). Following V32's rule a row
shows outside the popover only while it needs the person: waiting changes older than a day, a
file that could not be sent, a second version made in the last day.

### 9.4 Second versions

`thock::ShowSecondVersions`: "Lists the notes that have a second version beside them, from an
edit made on another computer at the same time." A picker; `enter` opens the note and its second
version side by side. Nothing else in the app treats these files specially. The words *conflict*
and *merge* do not appear in the interface.

### 9.5 Running without a screen

GPUI has a headless platform on Linux with windows that lay out and run without a display
(`crates/gpui_linux/src/linux/headless/`), and a headless mode on macOS. So the owner is the
same app, not a second program:

- `thock --headless <vault folder>` starts the app with no display, opens the vault in a
  headless window, and runs every service of §9.1 as it runs today. It logs to stderr and exits
  non-zero when the folder is not a vault.
- `thock --headless --receive <empty folder>` waits to be handed a vault (§11.1) and prints the
  link to paste on the current owner.
- `thock --headless --join <folder>` reads a link from standard input and does what
  `thock::JoinVault` does, for an editing computer with no screen.
- `thock service install <vault folder> [--dry-run]` writes a systemd user unit on Linux, or a
  launch agent on macOS, that runs the first command and restarts it on failure. It shows each
  file before writing and asks, as `thock-bridge connect` does.
- What needs a person at the owner is done from the terminal there: `thock owner status` (role,
  epoch, computers and when each last called, the phone's queue, second versions),
  `thock owner connect-computer`, `thock owner disconnect <name>`, `thock owner add-address`,
  `thock owner move-to` (reads the receiver's link). Each talks to the running service.
- An owner with a screen needs none of this. Leaving the app open is a supported owner.

Only one process may act for a vault folder on a machine. Whoever syncs holds an advisory lock
on `.thock/sync/lock` for as long as it runs, so a lock left by a process that died blocks
nobody. A window opened on the same folder while a service, or another window, holds the lock
is a viewer: it edits files, runs none of the jobs of §9.1 and no editing-computer loop, and
its status says that the other Thock on this computer does the syncing. A viewer whose other
window closes takes over within a few seconds; one that has seen a service stays a viewer until
it is reopened. A lock whose file is deleted or
replaced keeps nobody out, so its holder takes it again within seconds, and becomes a viewer when
another process was faster. The lock is taken when the app runs without a screen, when another computer has a
part in the vault (one is listed, the folder is a copy, or a handover is open), or when the lock
file already exists. A vault with one computer and a phone takes none, and behaves as before. The service cannot see unsaved text in a
viewer's editors, so §8.6 protects within one process only; the editor's own prompt covers the
rest, as it does for any other program.

The `thock owner` commands reach the service over a Unix socket only the user can open, under
the app's data directory. On macOS a launch agent runs inside a login session, and whether the
app can open its headless window with nobody logged in is not verified; the always-on owner
this version supports is Linux.

### 9.6 Secrets without a keychain

A service with nobody logged in cannot unlock the OS keychain. With `--headless` the listener's
private key, the vault key, the Plus credential and the connectors' tokens are kept in one file
under the app's config directory, readable only by the user, and the app says so when it writes
it. §12 names what that means. A window and a service on one machine keep their secrets in
different places, so `thock service install` offers to copy this vault's keys and sign-ins
from the keychain into the file (`thock service copy-keys` does it later); without that the
service starts with none of them. A Thock that does not find the key the listed computers know
it by never makes another, which would cut them all off: it says to copy the key, or to
disconnect them first. A service without the Plus connection of a vault that has a copy for the
phone does not hand the vault over either.

Connector sign-ins arrive with a handover (§11.1), so an owner that was handed a vault needs no
browser. A fresh sign-in on a headless owner (a new connector, an expired one) opens a browser
and listens on the loopback address today (`google_auth.rs`); headless, `thock owner sign-in <connector>`
prints the address instead, so the person completes it from another computer through a
forwarded port, and waits ten minutes for it. Readwise has no browser sign-in and takes its
token on standard input. Plus is connected with an invite code and Gmail archiving is a
separate consent; neither has a terminal form in this version, so they arrive with copied keys
or a handover. §16 #5.

### 9.7 Agents

- **The agents server runs on the owner only.** Its client list is a file in the vault
  (`.thock/state/bridge/clients.toml`, V55 §6.1), so it is on a new owner with the vault, and
  every paired client's token keeps working there. Each client needs only the new address:
  `thock-bridge pair` against the new owner replaces its entry (V55 §7). The files of
  `.thock/state/bridge/` travel from the owner only: it refuses a change of them from another
  computer, and an editing computer sends none and puts the owner's file back.
- **A former owner stops serving.** Its clients find nobody there, answer from their cache and
  keep their lines in the outbox (V55 G3) until they are pointed at the new owner.
- **Agents on the owner's own machine are not behind the wall** and are not limited to the two
  appends. This is V59 §10's existing rule for the desk's own agents. They work in the vault
  folder with their own file tools. *Connect an agent* on the owner offers "an agent on this
  computer", which pairs over the loopback address, marks the client `local` in `clients.toml`,
  and has `thock-bridge connect` set `THOCK_VAULT` to the vault folder; for a `local` client the
  read tools answer unwalled. The mark is for that one computer: a new owner clears it from every
  client before it records that it is the owner, and so does a copy that is kept as its own vault
  (§11.3), so it must be given again there with "an agent on this computer". Being able to edit is not a reason to: the vault's `AGENTS.md`
  rules apply unchanged.
- **Agents on an editing computer** (the Agent panel with the person's own agents, an agent in
  a terminal) edit that computer's copy, and their edits travel like any other.
- **The Thock Agent (the hosted agent)** runs on the owner with the Plus credential, as today,
  and on an editing computer that was allowed it, with that computer's agent credential
  (§7.8). There the Agent panel reads the entitlement with it and gets its own gateway key;
  everything else in the panel is unchanged. It works wherever the computer has internet,
  whether or not the owner is in reach. A computer that was not allowed it is offered what
  anyone without Plus is offered, and a line saying where to allow it.

## 10. Never two owners

Ownership is three things a computer holds, and a handover moves all three: the role in its own
state, the listener identity the editing computers follow, and, for a person with Plus, the one
working Plus credential with the vault key.

| Situation | What happens |
| --- | --- |
| A former owner still has the old Plus credential (in a backup, or an old app that never deleted it) | The credential stopped working when the new owner accepted (§7.7). The old app gets `401`, publishes nothing and acknowledges nothing. Edits made in that folder stay there, and are sent as changes once Thock is updated and the computer is an editing computer. |
| A handover's last reply was lost: both computers think they are the owner | For a person with Plus, only the new one's credential works. When the two next connect, the one with the lower epoch sees the higher one from the computer it offered the vault to, and steps down (§11.1). Its bases are the index it offered, which is what the new owner accepted, so every edit made on it since the offer differs from its base and is sent as a change. |
| An editing computer wants to be the owner without the owner's part | It holds no vault key, no Plus credential and no identity the others follow. An agent credential, if it has one, opens none of the owner's routes, for any app version (§7.8). It can keep its copy as a separate vault (§11.3), which changes nothing for the real owner, the phone or the other computers. |
| Someone copies the device secret off an editing computer | It lets them reach the owner, if they can reach its network, and read and propose like that computer. The owner disconnects it by name. |
| Someone opens a copied vault folder on a third computer | It is a separate folder that follows nobody and that nobody follows. Without the credential it cannot reach the Plus server. |
| A person without Plus | The first three rows hold without the credential: there is no shared place two owners could both write to. Editing computers follow one pinned identity, and only a handover gives a new one. |
| Two computers are handed the same vault at once | A handover is offered to one computer at a time; the owner refuses a second while one is open. |

## 11. Moving ownership

### 11.1 Handover

A handover runs over a connection between the current owner and the computer that will be the
owner. If the new one is already an editing computer, that connection exists. If it is a new
computer, it waits with `thock::ReceiveVault` (or `thock --headless --receive`), which makes its
identity, opens its listener and shows a link; the current owner's action dials it. Either way
the laptop never has to accept a connection to give a vault away.

The person does three things:

1. **Update** Thock on both computers.
2. **On the new owner:** *Receive a vault* into an empty folder, and copy the link. (Skip when
   it is already an editing computer.)
3. **On the current owner:** `thock::MoveVaultTo`, "Makes another computer of yours the owner of
   this vault. This computer keeps an editable copy." Paste the link, or pick the editing
   computer. Confirm.

The app then does the rest, and shows each stage:

1. **Files.** Everything the new owner lacks is sent, by the messages of §7.4: the current
   owner sends its rows and the new one asks for content with `get`, whichever of the two
   opened the connection. A waiting computer is proven by its fingerprint and proves the
   caller by the link's one-time code. The current owner is still the owner and can still be
   edited.
2. **Stop.** The owner drains the phone's queue, takes a history checkpoint named for the
   handover, and stops its jobs, in every window that shows the vault. The person can go on editing; nothing below depends on the
   folder holding still. It checks that the Plus server knows the rotation route (a
   rotation to the credential it already has, which changes nothing). A server that no longer takes
   the credential does not stop the move: a move that was declined after its rotation leaves it
   so, and the new owner has the one that works. The phone's queue is then left for the new owner
   to drain. It refuses to go on
   while the new owner has changes it has not sent or lacks any file.
3. **Offer.** It saves a copy of its index as it is at this moment, the **handover index**,
   and sends the new owner the epoch plus one, that index with `changes.log`, `applied.jsonl`,
   the list of other editing computers with their secret hashes, and, for a person with Plus, the
   vault
   key, the Plus credential and its Plus sync state. It also sends the connectors' sign-ins. If
   the person left "this
   computer keeps using the Thock Agent" ticked in the confirmation, which is the default
   with Plus connected, the owner first makes an agent credential for itself (§7.8) and keeps
   it. It writes down which secrets it offers. One of them that can't be read later stops the
   offer from being sent, and is asked for again: a keychain whose question was dismissed says
   that it has nothing. For as long as the vault is moving, no sign-in of this computer can be
   removed, from any window of this Thock: *Disconnect* and *Turn sync off* say "This vault is
   moving to another computer". The vault key goes only together with the Plus credential.
4. **Accept.** The new owner checks that every file it holds has the hash the handover index
   names, or was changed here on top of that hash. If one does not, it declines, follows the owner
   a little longer, and the owner offers again with a fresh index, ten times at most. A file that
   can't be read there ends the move with its name. It asks the Plus server whether the offered
   credential still works, by a rotation to itself, and writes nothing before it knows. If it was
   refused and an earlier try left a credential, that one is used again. If it was refused and
   none is found, or the server can't be asked in three tries, it declines and says so. It
   writes all of it to disk, and the secrets with a new Plus credential into one keychain entry named after the vault, which it reads back.
   Then it rotates to the new credential (§7.7), then records that it is the owner, answers with
   its name, addresses and fingerprint, and starts its listener and its jobs. A new owner that
   already has a Plus connection of its own refuses a vault that brings one. It looks again
   before it writes the vault's into the keychain: when Plus was connected there for another vault
   in the meantime, the move waits until that is disconnected, and says so. The connectors'
   sign-ins it had are replaced by the vault's. A vault key left from a connection that was ended
   is replaced too.
5. **Step down.** The former owner records that it is an editing computer of the new owner.
   Each file's base is its hash **in the handover index**, never the file's hash at this
   moment. That index is exactly what the new owner confirmed holding. So a note saved after
   the offer differs from its base, counts as changed here, and is sent to the new owner as
   the first thing after dialling; a file deleted after the offer is sent as a `delete`. What was
   left of an earlier move to this computer is deleted first, so that it can't take the vault once
   more from that. It deletes the vault key, the Plus credential and the connectors' sign-ins that it offered, and
   nothing it did not, and dials the new
   owner. Its listener key is deleted when no other editing computer is left to tell (stage
   7): at once if there is none, otherwise after the last one was told. Its Thock Agent goes on working with the agent credential.
6. **History.** The former owner pauses its history and sends `.thock/history/` to the new
   owner as large files, into `.thock/history-incoming/`. When all of it has arrived and
   checked, the new owner pauses its own history, moves what it kept since it joined to
   `.thock/history-since-joining/`, puts the incoming one in place, takes a checkpoint on top,
   and resumes. Both computers keep running throughout. The former owner then resumes its
   history as the local history of its copy. When the connection is lost it resumes at once and
   sends the rest later. Its copy can't be removed before the new owner has the history.
7. **The others.** Each other editing computer is told the new owner's name, addresses and
   fingerprint the next time it reaches the former owner, which keeps answering exactly that
   question, and nothing else, until each has been told or its copy is removed. Their secrets
   work on the new owner unchanged. One that cannot be told this way joins again with a fresh
   link into its existing folder (§9.2).

The phone does nothing and notices nothing. Agents are pointed at the new owner (§9.7).

**If it stops part-way.** Before stage 4's record nothing has changed. The former owner
cannot know that, though, once the offer has left: from then on it runs none of the owner's
jobs and offers the same again, across restarts, until the other computer declines or answers
as the owner. An offer cannot be withdrawn by hand (§16 #10). If the new owner fails
between rotating and recording, it finishes from what it wrote to disk when it starts again;
rotating twice to the same credential is harmless. Until then the copy there can't be removed,
kept as its own vault or joined again. Keys that can't be read are asked for again, once a minute,
and never taken to be gone, and if the record of the offer is damaged, the next offer of the same
vault finds the credential that was rotated to in the keychain, if the offered one is refused or
the former owner has deleted its own by then. An offered one that is accepted was not replaced by
the earlier try, or is of an account that was connected since, and is the one that moves. If the
keys are lost for good, or a file of what was written down is missing, the status there names the way out: with Thock closed, delete
`.thock/sync/taking.json` in that folder. It is a copy again then, and takes the next offer or
declines it. Declining leaves what the keychain has, so keys that were only unreadable are found
by a later try. If the credential was lost with the keys, Plus has to be connected again on the
former owner before the vault can move. If the answer of stage 4 is lost, the former
owner still believes it owns the vault; it finds its Plus credential refused, and on the next
connection sees the higher epoch and steps down (§10), with the handover index as its bases,
as in stage 5. It may have been edited for days by then, and may have applied changes from
other editing computers; all of that differs from the handover index and is sent. Stage 6
resumes like any interrupted transfer. The handover index is kept until the first full round
with the new owner has finished.

**About the history.** It is sent after the former owner has stopped being the record, so
nothing is added to it behind the copy. Until stage 6 finishes, time-travel on the new owner
reaches back only to the day it joined, and if the former owner is lost in that window the
older history is lost with it, though no note is. The status says so until it is done.

### 11.2 Going back

The same action in the other direction, from the computer that is now the owner. The computer
receiving the vault must then be able to accept connections from the others, like any owner; if
it cannot, it can still own the vault alone.

### 11.3 Replacing a lost owner

There is no takeover. An editing computer cannot make itself the owner of this vault, because
it holds none of the owner's part (§10), and that is deliberate: a work laptop can never take a
vault back by itself.

What it can do is keep what it has. `thock::KeepAsOwnVault` turns its copy, including changes it
had not sent, into a vault of its own that follows nobody, with the same vault id. Other
computers are then connected to it again, as in a new setup.

**With Plus,** the lost owner held the only two things that open the server's copy: the Plus
credential and the vault key. The server keeps only the credential's hash, an account is made
only from an invite code (`handleConnect`), and no route gives an existing account a new
credential. So the rebuilt vault starts again on the server too:

1. The person gets an invite code, as for any new connection to Plus, and connects Plus on the
   new owner. This is a new account with its own allowance.
2. They turn sync on there, which makes a new key and uploads the vault, and pair the phone
   again.
3. The operator of the server ends the old account (the existing admin revoke). The old copy
   then lapses, and thirty days later the server deletes it (contract §3.4). Until the operator
   does this the old copy stays, readable by nobody but the phone.

**The phone's captures.** Those the lost owner had applied and sent on to this computer are in
its files. Those still in the old vault's queue can be opened only with the old vault key, by
a desk that no longer exists; they are not recoverable from the server. The phone still shows
them in its own notes until it is paired again, so the confirmation says: look through the
phone for recent captures and copy what is missing before pairing it again.

**Gone with the lost owner,** stated in the confirmation: its history, the queued captures
above, the connectors' sign-ins, the phone's pairing, and the old account's remaining
allowance. An agent credential on this computer keeps working on the old account until the
operator ends that account; the new owner then gives this computer a new one. A backup of the
owner is the answer to all of it: restored, it is the owner again,
with its key and credential, and §8.7 brings the editing computers back in step.

*Alternative, not in this version:* a recovery sheet shown once when sync is turned on, holding
the vault key and a second credential for the account, kept by the person away from their
computers. With it a new owner could resume the same account, server copy and phone pairing
with no invite, no operator and nothing lost from the queue. It needs a second credential per
account on the server and a place the person really keeps it (§16 #9).

If the lost owner comes back, it is still the owner of its own vault. The person picks one,
removes the other's copy or joins it to the first with `thock::JoinVault` into its existing
folder, where every file that differs is sent and becomes a second version if both changed.

## 12. Privacy, and what a company laptop still holds

- **What the Plus server can read.** Of the vault, exactly what it reads today. New: for each
  computer allowed the Thock Agent, the name the owner gave its credential, and when that
  credential was last used. A computer without one does not exist for the server.
- **What the local network can see.** That two addresses hold an encrypted connection, and how
  much moves on it. The owner's `.local` name is visible as any computer's is.
- **An editing computer holds the vault.** While it is connected it has every file in plain
  form, its own history of the copy, and the app's caches and logs. Beside that it holds one
  device secret and the owner's fingerprint and addresses. It holds no vault key, no Plus
  credential, no connector sign-in. If the person allowed it, it also holds an agent
  credential.
- **What that secret can do.** Reach the owner, from a network that can reach it, and read and
  propose changes like that computer. It cannot add a client to the agents server's list, which
  would outlast disconnecting it (§9.7). It cannot publish to the phone, cannot touch the Plus
  account, and cannot make the computer the owner. A paired computer can change files that agents on the owner
  read as their settings, for example hooks, so connect only computers you trust as much as the
  owner.
- **What an agent credential can do, if taken from the laptop.** Use the Thock Agent on the
  person's account until the month's allowance is spent or the credential is ended, and read
  the plan's name and balance. Nothing of the vault, the phone or the account. The owner ends
  it by the computer's name, and *Remove this copy* ends it from the laptop itself.
- **A former owner.** A handover deletes the vault key, the Plus credential, the connectors'
  sign-ins and the listener key from it (§11.1), and the credential it had is dead on the
  server whether or not the deletion reached every copy. An entry that a Mac may not show to Thock is
  deleted all the same. A computer that ran Thock both with a
  window and as a service can have the keys twice, in the keychain and in the service's file
  (§9.6). A window deletes from both what is the same in both; a sign-in the service made itself
  stays in its file. A service can't reach the keychain, so after it hands the vault over the
  keychain may still hold the vault key, the connectors' sign-ins, which still work, the listener
  key and the dead Plus credential, and `thock owner move-to` says so. A vault key whose Plus
  connection was ended before the move is not handed over and stays. The vault key in an old backup of that
  computer opens nothing without a credential to download with. To be certain, *Turn sync off*
  and on again at the owner makes a new key (V34 §9), and the phone is paired again.
- **Removing the copy** (`thock::RemoveThisCopy`) deletes the folder, the local history, the
  device secret (from a service's file too, when a window does it) and the sync state, and the
  owner forgets the computer. It ends the agent
  credential on the
  server. It cannot reach copies
  the computer made on its own: system backups, search indexes, an employer's backup or
  monitoring tools, swap, and blocks the disk has not reused. A person who needs those gone has
  to deal with them outside Thock. *Disconnect* from the owner's side stops the syncing and
  deletes nothing there.
- **Secrets in a file on a headless owner** (§9.6). Anyone who can read that user's files on
  the owner can read the vault and act as its owner. Disk encryption and account hygiene there
  are the person's.
- **A listener on the owner.** It is open only while a second computer is connected to the
  vault, answers nothing before the TLS handshake and a valid secret, and is meant for a home
  or private network. Callers from public addresses are dropped unless the person chose an address
  to listen on (§7.1). Exposing its port to the internet is not needed and not recommended.
- **Two computers on different versions.** The `protocol` number in `hello` (§7.4) decides.
  The owner refuses what it does not know with a sentence, and nothing is applied wrongly.
- **Release order.** The two server changes are inert until an app calls them. Everything in the
  app is between two computers of one person and ships behind one switch (§13).

## 13. Delivery

Eight steps, built in order and shipped as one pull request. Each step is small enough for a
fresh session that reads this spec and the files the step names. A step is done when its tests
pass in `thock/script/test`; it ends by ticking its box here and noting what the next step must
know. Where a step below says "first pull request" and "second pull request", read the server's
part and the app's part of that step: both are in the one pull request.

**Release order.** Merging the pull request deploys the two server changes (steps 7 and 8) at
once, while the app reaches people only with a later release. So the server changes must be
harmless to every app version in use on the day of the merge: they change nothing until called,
and no existing credential gains or loses a route. The server suites test exactly that (the
whole existing suite passes unchanged, and each new credential is refused on every route it
must not open). Step 2 fixes a fault that exists today and is not behind any switch. Steps 3 to
8 sit behind one switch, `vault_sync.computers` in the app's settings, which the end of step 8
turns on; the release that carries this pull request is the one that makes the feature exist.
An app older than it never meets the feature except as the former owner of §10, whose
credential is refused.

- [x] **Step 1 — The rules.** `thock_sync_core`: the owner's decision for `put` and `delete`
  (§8.2), the editing computer's rule for a row, a local change and a result (§8.1), and the
  second version's name (§8.3), as pure functions, with fixtures under `fixtures/computers/v1/`.
  No Swift port: the phone never sees these.
  **Tests:** every rule of §8.2 as a fixture, each applied twice with the second a `noop`, and
  each with the log line present but the file not yet written; sequences as fixtures: *three
  saves in a row, no other editor: no second version*; *two saves closer together than a reply:
  no second version*; *a collision, then two more saves from the same sender: one second
  version, holding the last save*; *a phone append between two saves: one note*; *a week of
  phone appends and one laptop edit with the old base: one note with every append*; *a new note
  made on both sides, the owner's by a phone capture: one note*; *the second version edited by
  hand on the owner, then another save: a new second version*; *a lost result, the same change
  sent again: the same outcome and the same files*; *join into a folder that already holds
  different files: nothing overwritten*; the check value as a pure function, and reconciling
  (§8.7) as fixtures: *the owner restored to an older version of a note the editing computer
  holds newer and unchanged: the newer text is applied or becomes a second version, and is
  never replaced*; *the same with the owner having edited the note after the restore: both
  texts exist*; *a rebuilt index over unchanged files: nothing moves*; *bases taken from an
  offered index, a file edited after it: sent, not replaced*.

- [x] **Step 2 — Unsaved text, and the log.** §8.6 for what the owner applies today, the
  phone's writes, in `vault_sync.rs`; `applied.jsonl` for those writes. Not behind the switch.
  **Tests:** with a note open and unsaved, a phone write waits, the note is saved after the
  pause and the write is applied to the saved text, the editor ends clean with both; a person
  who keeps typing holds the batch without losing a keystroke; a keystroke made in the same
  instant as a replacement is never lost; a crash after the log line and before the file
  re-runs to the same file; the log drops lines older than 30 days.

- [x] **Step 3 — The connection.** `computer_link.rs`: the owner's identity, the listener and
  when it is open, the link, pairing, `computers.toml`, `hello` and `welcome`, framing, `ping`,
  dialling with the address list and the growing pause, the two lines and resuming of §7.5,
  `get`. `thock::ConnectComputer` and `thock::AddOwnerAddress`.
  **Tests:** a client with the wrong fingerprint refuses the owner; a wrong or reused code and
  an unknown secret are refused, and five in a row close the listener to that address; nothing
  is readable on the wire (a test that captures the bytes and finds no path or content); a
  vault with no second computer has no listener; an address that stops answering is replaced
  by another from the list; a 300 MB file in transfer delays a small message by at most one
  frame; a transfer cut at any byte resumes and ends with the right hash; a file that changed
  during its transfer is not left half-written; an unknown `protocol` is refused with its
  sentence; `continues` is true for a position the owner's log holds with the same check
  value, and false for a missing one, a different one, and a position above the head.
  Keystroke tests for the modals.

- [x] **Step 4 — The owner's side.** `vault_role` and the table of §9.1 with the *Runs on …*
  lines; `index.json` and change numbers; rows pushed as files change; applying `put` and
  `delete` with every rule of §8.2, rule 7 included if §16 #2 says so, and the recording of the
  agents server's appends and the jobs' section edits (§8.4); `thock::ShowSecondVersions`;
  `thock::DisconnectComputer`; the computers list in the popover.
  **Tests:** for each owner-only service, a test that it starts as `Solo` and `Owner` and does
  not as `Editor`; `Solo` behaviour is covered by the existing suites passing unchanged; each
  rule of §8.2 end to end against a simulated editing computer, with the reply sent only after
  the file is in place; a crash after the log line, after the file, and after the reply each
  re-run to the same files; a phone batch and a `put` for one note apply one after the other
  and both land; a `put` for a note with unsaved text on a windowed owner waits for the pause
  and does not hold up a `put` for another note; a calendar section update followed by a `put`
  with the older base gives one note; a hand edit on the owner in between gives a second
  version; the owner's own edit reaches a connected computer as a row; a second version of a
  daily note is not read as a daily note by the timeline; what is published to the Plus server
  is unchanged by a PDF and a 5 MB note arriving from a computer; a keystroke test for the
  picker.

- [x] **Step 5 — The editing computer.** `thock::JoinVault`, the loop of §8.1, the status
  strings, `thock::RemoveThisCopy`, `thock::KeepAsOwnVault`.
  **Tests:** two simulated computers and a phone: an edit, a new file, a rename and a delete
  each reach the owner, and the text ones the phone; an owner's edit reaches the editing
  computer; edits made with the owner out of reach are sent once, newest content, on return;
  an edit made with the app closed is found on open; both computers edit one note and both
  texts exist on both afterwards, one as a second version; many saves of one note with no
  other editor make no second version; after a real collision, three more saves leave one
  second version and, once typing stops, the owner's text in the note here with a notice; a
  refused change keeps the file and its base and is listed; a connection dropped at each point
  of a `put` ends with the same files as an undisturbed one; **unsaved text:** a row for a
  note open with unsaved changes leaves the editor and the file alone, and after the save both
  texts exist; a copy removed leaves no secret, state or folder, and the owner has forgotten
  it; a copy kept as its own vault stops dialling; **a restored owner:** the owner's folder and
  `.thock/sync/` are put back to an earlier state, with and without `index.json`, and the
  owner is then given enough new changes for its numbers to pass the editing computer's
  position before it reconnects: in each case no file on the editing computer is replaced by
  older text, every newer text ends on both computers as the note or a second version, and a
  status sentence says what happened; a restored editing computer just catches up. **Speed:**
  over a local connection in the
  test, a saved 10 KB note is on the other side within one second. Keystroke tests for the
  modals.

- [x] **Step 6 — Running without a screen.** `--headless`, `--join`, `thock service install`,
  the `thock owner` commands, the file for secrets, the single-process lock.
  **Tests:** a headless app on a `FakeFs` vault starts every service of §9.1, applies a phone
  write and answers a `put`; a second process on the same folder does not sync; the secrets
  file is created user-only; `service install --dry-run` writes nothing. By hand, once: the
  service survives a restart of a machine with nobody logged in.

- [x] **Step 7 — The Thock Agent on an editing computer.**
  *First pull request, server:* migration `0005` and the routes of §7.8; the allowance loop
  and `revokeUser` over every key; the contract's §13. *Merging deploys.*
  **Tests (Go):** an agent credential reads the entitlement and gets its own gateway key; it
  is `401` on every other route of the service, one auth case per route, vault, phone, pairing,
  reset, rotate, disconnect and delete included; spend on it counts against the one allowance
  and an exhausted allowance switches every key off and a new cycle switches them on; deleting
  it ends its gateway key; it can end itself; disconnecting Plus ends all of them; a rotation
  leaves them working; a phone credential cannot make or list them; the whole existing suite
  passes unchanged.
  *Second pull request, app:* the checkbox and the row's toggle, `allow-agent` and
  `revoke-agent`, handing the credential over the connection, its own keychain entry, the
  Agent panel reading the entitlement with it on an editing computer, ending it on
  *Disconnect* and *Remove this copy*.
  **Tests:** an allowed editing computer shows the Thock Agent with the owner out of reach; one
  not allowed shows the line saying where to allow it; turning it off on the owner ends it on
  the server and the panel falls back; *Remove this copy* ends it with the owner out of reach
  and leaves no keychain entry; the keychain entry the Plus credential uses stays empty on an
  editing computer, so an older app there finds no Plus connection.

- [x] **Step 8 — Handover, agents, and turning it on.**
  *First pull request, server:* `POST /v1/credential/rotate` (§7.7) and its line in the
  contract's §13. *Merging deploys.* **Tests (Go):** after a rotation the old credential is
  `401` on every route it used to open and the new one is accepted; the same hash twice changes
  nothing; a phone credential and an agent credential cannot call it; the whole existing suite
  passes
  unchanged.
  *Second pull request, app:* `thock::ReceiveVault`, `thock::MoveVaultTo`, `--receive`, the
  stages of §11.1, stepping down on a higher epoch, the redirect for other editing computers;
  the agents server on the owner only and the `local` client of §9.7; the switch on;
  `thock/TESTING.md` learns the by-hand runs of §11; the Agents Routine's docs learn the owner;
  `VISION.md` §12 gains the entry; V34's §4.4 and §16 #10 point here; this spec's status
  changes.
  **Tests:** a handover between two simulated computers with a phone writing throughout loses
  nothing, and the phone's next pull and write work against the new owner; a handover stopped
  after each stage restarts to one owner; **a note saved on the former owner during each
  stage, and one deleted, both end on the new owner**, and none is replaced by the new
  owner's older version; the same after a lost answer followed by a day of edits on the
  former owner and a change it applied from a third computer; a lost answer at stage 4 ends with
  the former owner
  stepped down and its edits present, as the note or a second version; a former owner sending
  the old credential publishes nothing; after the history has arrived a checkpoint from before
  the handover can be restored on the new owner, what it kept since joining is in its side
  folder, and the next checkpoint lands on the adopted history; a third computer learns the
  new owner from the former one and its secret works there; the former owner's keychain holds
  no key, Plus credential or sign-in, and its Thock Agent works with an agent credential made
  before the rotation; the agents server stops on stepping down and starts on
  accepting with the same clients; a `local` client reads a walled note and a remote one does
  not. Last check, by hand: a real handover per §11.1 between a Mac and a Linux computer with a
  phone paired throughout, restoring an old checkpoint on the new owner, a week-old edit sent
  on return, and back per §11.2.

## 14. Who this is for

### 14.1 One computer and a phone

Today's setup. No listener, no role shown, nothing asked. Verified by the existing suites
passing unchanged at every step.

### 14.2 A desktop at home and a laptop

The desktop is the owner, windowed, left on or not. The laptop is an editing computer. While
both are on at home, each sees the other's saves in about a second. While the desktop is off or
the laptop is out, each works alone, and the laptop's changes are sent when they meet again.
The phone follows the desktop, as today.

### 14.3 An always-on server with no screen

The owner runs as a service (§9.5). The person edits on one or more editing computers and the
phone. Phone captures are applied within about a minute at any hour, mail and calendar arrive
around the clock, and agents at home always find the vault. A laptop away from home reaches it
over the person's own private network, or keeps its changes until it is home. First version
limits: a fresh connector sign-in needs a forwarded port or one windowed run (§9.6), and a NAS
that cannot run the Linux build of the app is out of scope.

### 14.4 Replacing or losing the owner

A planned replacement is a handover (§11.1). A lost owner is rebuilt from a copy (§11.3), with
its stated losses.

### 14.5 Two computers that are rarely on together

One is the owner. Nothing moves between them until both are on and can reach each other, so
each can be days behind the other, the phone sees only what the owner has, and the chance of a
second version grows with the gap. This loses nothing and is not comfortable. The remedies in
this version: leave the owner on; or hand ownership to whichever computer is being used for a
stretch, which is one action when both are on (§11.1); or add an always-on owner. §14.7 says
what would remove the wait.

### 14.6 A work laptop

Any of the above where the editing computer belongs to someone else. It dials out and accepts
nothing, holds one secret and, if allowed, a credential good only for the Thock Agent, cannot become
the owner, and can be
removed in one action. §12 says what that does not reach. Keeping chosen folders off that one
computer is the natural next step (§16 #4); the owner sees every `get` and could refuse some.

### 14.7 Later: a fallback through a server

Not designed here. For this spec not to block it, three things are kept true. The messages of
§7.4 mean the same whatever carries them: a `put` names its base and content hash, can be
delivered twice or late, and gets one outcome. The rules of §8 do not depend on a quick answer,
only on the answer arriving. And the owner stays the only computer that decides. A fallback
would then be a second way to deliver the same messages, stored sealed on the Plus server while
the owner is out of reach, and its cost is what this version avoids: an editing computer would
need the vault key and a device credential of its own on that server.

## 15. Decision log

| # | Decision | Choice |
| --- | --- | --- |
| 1 | How computers reach each other | **Directly, over one encrypted connection the editing computer opens.** *Rejected: through the Plus server, as queued writes beside the phone's.* That route reused the queue, but every save would cross the internet twice and wait for the owner's next poll, up to a minute, between two computers in the same room. It also put the vault key and an account credential on every computer, needed Plus for a second computer, and added device roles, an owner token, upload storage and a phone filter to the server. The main editor is often not the owner, so the slow path would have been the usual one. |
| 2 | Who applies a change from another computer | **The owner alone**, one change at a time, answering at once. *Rejected: every computer publishes and the newest wins*, which has two judges of every collision. |
| 3 | Two versions of one file | **Keep the owner's, save the other beside it.** No lock, no merge between computers (§8.5). |
| 4 | What an editing computer sends | **The file's current content and the hash it started from**, found by comparison, not from a log of edits. |
| 5 | When an editing computer's base moves | **When it takes a version from the owner, or when the owner answers what it sent** with anything but `refused` or `busy`. |
| 6 | Typing on after a collision | **The same second version is updated**, found by its content being the change's base. |
| 7 | Unsaved text | **Sync never writes under it.** An editing computer waits for the save; an owner waits for a pause and saves. This also closes the same gap for phone writes today. |
| 8 | Which side connects | **The editing computer, always.** A handover to a new computer has that computer listen, so a laptop never has to. |
| 9 | The listener | **Its own, with TLS and a pinned key.** Not the agents server (§7.1). |
| 10 | What guards ownership | **The owner's part is held by one computer and moved by a handover:** the pinned identity, and with Plus the one working credential, replaced on the server at each handover. No takeover. |
| 11 | What an editing computer holds | **Its copy and one device secret,** and an agent credential if the person allows it. No vault key, no Plus credential. |
| 12 | What the owner runs | **The same app**, windowed or headless. No second program to keep in step. |
| 13 | The phone and the Plus server | **The phone is unchanged.** The server gains a route that replaces the credential and a credential for the Thock Agent. The owner publishes what the desk publishes today. |
| 14 | The agents server's clients | **Their tokens are in the vault and move with it**; each needs only the new address. |
| 15 | Agents on the owner's machine | **Unwalled and unrestricted**, as V59 §10 already treats the desk's own agents. |
| 16 | History at a handover | **Sent after the former owner steps down, adopted in place of the new owner's short one,** which is kept beside it. |
| 17 | Away from home | **Changes wait** on the editing computer until it reaches the owner, at home or over the person's own private network. No server fallback in this version (§14.7). |
| 18 | An owner whose record does not continue (lost index, restored backup) | **Detected by a check value over the sequence of changes, sent at every connect.** The editing computer then replaces nothing until the owner has confirmed holding each of its files (§8.7). |
| 19 | Bases after a handover | **The index that was offered and accepted,** not the files as they are when the former owner steps down. |
| 20 | A lost owner with Plus | **A new account and a new server copy,** with existing routes; the operator ends the old account. No takeover and no server change for it. |
| 21 | The Thock Agent on an editing computer | **A credential of its own kind, made by the owner and handed over the direct connection,** kept in a separate table so no owner route can ever accept it. *Rejected: sending the agent's requests through the owner,* which stops working away from home. |
| 22 | File size between computers | **No limit.** Nothing is stored on a server and content is streamed. |

## 16. Open decisions

Items marked *Decided* were settled on 2026-12-30. The others are written as the draft assumes
them, and the answer is recorded here before the step it affects.

1. **How the owner runs on an always-on computer.** *Assumed:* headless as a service is built
   (step 6) and a windowed app left open is equally supported. *Alternative:* windowed only at
   first, dropping step 6; an owner then needs a logged-in desktop session. *Affects:* step 6.
2. **Replaying small writes (§8.4).** *Assumed:* in the first release, inside step 4, with the
   agents server's appends and the jobs' section edits recorded. *Alternative:* leave it out; a
   phone capture or a calendar update into a note with unsent laptop edits then makes a second
   version each time. *Affects:* step 4.
3. **The per-file limit between computers.** *Decided:* no limit. Nothing is stored anywhere
   but the two computers and content is streamed; a file is refused only when the disk cannot
   hold it. *Affects:* step 3.
4. **Keeping folders off one computer.** *Decided:* not in this version; an editing computer
   gets everything. On this route it would be a list on the owner per computer. *Affects:* a
   follow-up spec.
5. **Connector sign-in on a headless owner.** *Assumed:* sign-ins arrive with a handover; a
   fresh one prints the address for a forwarded port (`thock owner sign-in`).
   *Alternative:* a device-code flow, which needs a different kind of Google client.
   *Affects:* step 6.
6. **History on an editing computer.** *Decided:* it keeps a local history of its copy, deleted
   with the copy. *Affects:* step 5.
7. **Who may replace a lost owner.** *Decided:* an editing computer cannot take ownership by
   itself. On this route that needs no setting: it holds nothing to take it with (§11.3).
8. **The Thock Agent on an editing computer.** *Decided:* it works there, away from the owner
   too, with a credential good for the agent and the balance only (§7.8). *Affects:* step 7.

9. **A recovery sheet for a lost owner (§11.3).** *Assumed:* none; a lost owner with Plus
   means a new account and pairing the phone again. *Alternative:* the sheet described there.
   *Affects:* a follow-up spec and one server change.

10. **An offer whose receiver never comes back (§11.1).** *Open.* As built, the former owner
    stays "moving" with its jobs stopped until the receiver answers; nothing is lost, but the
    phone's queue is not drained meanwhile. *Alternative:* an action that takes the vault
    back, safe with Plus (the rotation decides who owns it) and a risk of two owners without.

Smaller ones the step that touches them may settle and record: the port number; the frame
size and the 1 MB line between small and large; whether a second version older than some age
is offered for tidying; whether rows carry content inline above 256 KB on a fast network.
