# Two computers, one vault: fixtures, v1

The rules of `thock/specs/v65-vault-owner.md` §8 as data, read by `tests/computers.rs`. All of it is
written by hand: edit the JSON directly. The phone never sees these rules, so nothing here is read
by the Swift runner, which reads `fixtures/v1/`.

Files are written as their text, and a hash is the hex SHA-256 of that text. The sender is always
`work-laptop` and a change is made at `2026-12-30T14:05:00Z` unless a step sets the clock. A small
write is a write document of `v34-vault-sync-api.md` §7.

## `rules.json`: the owner's decision (§8.2)

A list of cases, at least one for every rule:

```
name, rule       the rule of §8.2 that decides, "1" to "8", or delete-applied, delete-changed,
                 delete-missing
path             the note the change is for
files            the owner's folder before: {path: text}
log              the owner's applied.jsonl, oldest first, of
                   {"small_write": {path?, before, after, write}}      before null: no file
                   {"computer_change": {id, base, content, outcome, second_version?}}
change           {id, base, content, not_text?}   base null: no file; content null: a delete;
                                                  not_text: treat the content as not UTF-8
decision         noop | apply | update_second_version | create | replay | new_second_version, or for
                 a delete remove | noop | keep
outcome          what the sender is told
second_version   the path the sender is told, if any
after            the owner's folder after
```

A runner, per case: apply the change and compare all of it; apply the same change again, which must
do nothing and give a `put` the same answer; then start over, stop after the log is written and
before the file is, and apply the change again, which must end in `after`.

## `sequences.json` and `reconciling.json`

What one owner, one editing computer and a phone do in order, and what both folders must hold at the
end. `reconciling.json` holds the cases of §8.7, where the owner's record stops continuing.

```
name
owner            the owner's folder at the start
computer?        the editing computer's folder at the start. Missing: it has joined and is in step.
                 Present without `offered`: it has never been connected.
offered?         the index a former owner offered (§11.1), as {path: text}: its bases
steps            see below
after_owner      the owner's folder at the end
after_computer   the editing computer's folder at the end
second_versions  how many second versions the owner holds at the end
notice?          whether the person was told of one; missing: whether second_versions is above 0
puts?            how many times a put was sent, repeats included
```

Steps, by their `do`:

```
computer_writes {path, text}    saves a file; the app sees it at once
computer_deletes {path}
computer_types {path, text}     leaves text unsaved in an editor
computer_saves {path}           saves that text
computer_restarts               its state goes to disk and back
owner_writes, owner_deletes     an edit by hand on the owner
small_write {write}             a write from the phone, applied and logged
disconnect, connect             a dropped connection loses the messages under way; connecting sends
                                hello, and queues the owner's rows and caught_up
deliver_to_owner                hands over one message, with its rows and result queued in return
deliver_to_computer             hands over one message
settle                          hands over everything until nothing moves
owner_crashes_on_next_change    after the log line, before the file; drops the connection
owner_is_busy_after_next_change the change is carried out, and the answer is `busy`
owner_cannot_record_next_change the same, and the index gets it only with the owner's next change
backup, restore {with_index}    puts the owner back as it was, with its index or with a rebuilt one
rebuild_index                   a new index over the files as they are
clock {at}
expect {owner?, computer?, waiting?}   checks the folders, and the paths changed on the computer
```

## `check_values.json`

`first` is the random value for change number 0. Each of `changes`, in order, gives the check value
of `number` from the one before it; `hash` null is a deleted file. The value is
`hex(sha256("thock-change/1" 0 previous 0 path 0 hash 0 number))` with `0` a zero byte, `deleted` in
place of a missing hash, and the number in decimal. `continues` lists what a computer sends in
`hello` and whether an owner holding exactly these changes continues from it.

## `names.json`

`names`: the first names, in order, a second version of `path` made by `device` at `made_at` may
take. `second_versions` are paths recognised as second versions, `ordinary` ones that are not.
