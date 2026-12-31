//! The part of vault sync (spec `thock/specs/v34-vault-sync-api.md`) that must
//! behave identically on the desk and on the phone: how a write document is
//! read, how it finds its target in a note, how it is applied, how lines and
//! sections are hashed, and how blobs are sealed; and the rules two computers
//! follow when both edit one vault (spec `v65-vault-owner.md`). No I/O, no
//! async, no UI, so the same code compiles for iOS.

mod apply;
mod computers;
mod dates;
mod envelope;
mod health;
mod inbox;
mod markdown;
mod reminder;
mod tags;
mod write;

pub use apply::{Applied, Outcome, apply, effect_present};
pub use computers::{
    AppliedLog, AppliedRecord, ChangeOutcome, ChangeResult, ComputerChangeRecord, DeleteChange,
    DeleteDecision, EarlierAnswer, EditingComputer, EditorAction, EditorNotice, LocalFile,
    PathState, Position, PutChange, PutDecision, RefusedChange, Replayed, Row, SecondVersionName,
    SentChange, SmallWriteRecord, Stamp, already_here, check_value, continues, decide_delete,
    decide_put, is_second_version_path, reduce_device_name, replay, second_version_name,
    second_version_names, small_write_between,
};
pub use dates::{format_date, parse_date};
pub use envelope::{Context, SealError, content_hash, key_check, open, seal, seal_with_nonce};
pub use health::{
    Bedtime, CHECK_IN_PATH, CheckIn, CheckInDefinition, CheckInItem, DAY_ROLLOVER_HOUR, ENERGY_MAX,
    ENERGY_MIN, Energy, HEALTH_HEADING, HEALTH_LOG_DIR, HealthEntry, HealthLogLine,
    HealthPlacementError, HealthRecord, MAX_ENERGY_TIMES, MEDICATIONS_PATH, Medication, Schedule,
    Sleep, Vitals, Workout, bedtime_on, check_in_day, energy_log_line, energy_readings,
    format_duration, format_health_log_line, health_key, health_log_path, health_log_seed,
    health_log_title, health_section_lines, health_section_operation, health_section_versions,
    open_energy_slot, parse_check_in, parse_health_log_line, parse_health_section,
    parse_medications, place_health_section,
};
pub use inbox::{
    ARCHIVED_AUTOMATICALLY, DecisionClass, INBOX_ARCHIVE_DIR, TRIAGE_LOG_PATH, TriageLogLine,
    archive_path, decision_class, inbox_has_body, inbox_task_line, is_automatic,
    parse_triage_log_line, triage_log_line,
};
pub use markdown::{heading_key, line_hash, section_hash};
pub use reminder::{
    Appearance, DEFAULT_DAY_HEADING, DailyNotes, Due, Group, ID_LENGTH, LineReminder,
    MIRROR_TEXT_CHARS, MirrorLine, MirrorMark, NoteHeading, ReminderConfig, ReminderState, Task,
    Token, When, add_id, attach, close, cut_text, drop_token, group, heading_matches,
    id_from_bytes, id_marker, index_link_line, is_id, is_reminder_path, mirror_text, note_headings,
    note_link, parse_line, parse_note, place_token, reminder_text, reopen, rewrite, snoozed_due,
    strip_reminder, token_text, trailing_comments_start, trailing_metadata_start,
};
pub use tags::{
    LineTag, TaggedLine, front_matter_date, line_date, line_tags, normalize_tag, note_tags,
    parse_note_tags, tag_matches, tagged_text,
};
pub use write::{Anchor, Heading, Operation, Place, Placement, Write, WriteError, parse_write};

use unicode_normalization::is_nfc;

/// Extensions that sync (spec §4.1), compared case-insensitively.
pub const SYNCABLE_EXTENSIONS: [&str; 5] = ["md", "txt", "toml", "json", "csv"];
/// The picture formats that sync as binary snapshots, from the vault's
/// images folder only (V39 §6.1).
pub const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];
/// Folders whose contents never sync, whatever their extension.
pub const EXCLUDED_PREFIXES: [&str; 6] = [
    ".thock/history/",
    ".thock/history-incoming/",
    ".thock/history-since-joining/",
    ".thock/cache/",
    ".thock/sync/",
    ".git/",
];
/// Longest path the server accepts, in bytes of UTF-8.
pub const MAX_PATH_BYTES: usize = 1024;

/// Whether `path` is one the desk may upload and the phone may write to
/// (spec §4.1): relative, `/`-separated, NFC, allow-listed extension, and not
/// under a folder that sync ignores.
pub fn is_syncable_path(path: &str) -> bool {
    well_formed_extension(path).is_some_and(|extension| {
        SYNCABLE_EXTENSIONS
            .iter()
            .any(|allowed| extension.eq_ignore_ascii_case(allowed))
    })
}

/// Whether the file at `path`, relative to the vault, goes to the person's
/// other computers (V65 §7.5): any file, whatever its extension, but for the
/// app's own records and the files sync itself leaves for a moment. Also
/// `false` for a path that is no plain relative one, so a path that travels
/// can be joined to the vault's folder; symbolic links are the caller's to
/// look for.
pub fn travels(path: &str) -> bool {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return false;
    }
    if path.contains('\\') || path.chars().any(char::is_control) {
        return false;
    }
    if path
        .split('/')
        .any(|segment| matches!(segment, "" | "." | "..") || segment.len() > 255)
    {
        return false;
    }
    // A repository anywhere in the vault: its hooks and settings run commands
    // on the computer that has it.
    if path.split('/').any(|segment| folded(segment) == ".git") {
        return false;
    }
    // On some disks `.Thock/Sync` is the same folder, and so is one with the
    // long s of `.thock/\u{17f}ync`. None of the app's folders has such a
    // letter, so all of them are refused there.
    let mut segments = path.split('/');
    let first = segments.next().unwrap_or_default();
    if folded(first) == ".thock" && !(first.is_ascii() && segments.next().is_none_or(str::is_ascii))
    {
        return false;
    }
    let lower = format!("{}/", path.to_lowercase());
    if EXCLUDED_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let is_staged = name.strip_prefix(".tmp").is_some_and(|random| {
        random.len() == 16 && random.bytes().all(|byte| byte.is_ascii_hexdigit())
    });
    !is_staged
}

/// Whether only the vault's owner writes the file at `path`, which travels to
/// the other computers and never from them (V65 §9.7): the state of the agents
/// server. A client written into its list would keep its access after the
/// computer that wrote it is disconnected.
pub fn only_the_owner_writes(path: &str) -> bool {
    let lower = format!("{}/", path.to_lowercase());
    if lower.starts_with(".thock/state/bridge/") {
        return true;
    }
    // To some disk a name with other letters may be `bridge` too.
    let name = lower.strip_prefix(".thock/state/");
    name.is_some_and(|rest| !rest.split('/').next().is_none_or(str::is_ascii))
}

/// A name as the most lenient disk compares it: without case, and without the
/// characters that can't be seen.
fn folded(name: &str) -> String {
    name.chars()
        .filter(|character| {
            !matches!(character,
                '\u{200c}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{206a}'..='\u{206f}'
                | '\u{feff}')
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether `path` is a picture that syncs as bytes (V39 §6.1): the same
/// path rules, an image extension, and the first segment is the vault's
/// images folder. Folder and extension both, so the text boundary V34 drew
/// stays explainable in one sentence.
pub fn is_syncable_image_path(path: &str, images_dir: &str) -> bool {
    let images_dir = images_dir.trim_matches('/');
    if images_dir.is_empty() {
        return false;
    }
    let Some(extension) = well_formed_extension(path) else {
        return false;
    };
    path.strip_prefix(images_dir)
        .is_some_and(|rest| rest.starts_with('/'))
        && IMAGE_EXTENSIONS
            .iter()
            .any(|allowed| extension.eq_ignore_ascii_case(allowed))
}

/// The extension of a path that passes every rule of spec §4.1 but the
/// allow-list, or `None`.
fn well_formed_extension(path: &str) -> Option<&str> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES || !is_nfc(path) {
        return None;
    }
    if path.starts_with('/') || path.ends_with('/') || path.contains('\\') {
        return None;
    }
    if path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return None;
    }
    if path.chars().any(char::is_control) {
        return None;
    }
    if EXCLUDED_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
    {
        return None;
    }
    let (stem, extension) = path.rsplit_once('.')?;
    if stem.is_empty() || stem.ends_with('/') {
        return None;
    }
    Some(extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_sync_from_the_images_folder_only() {
        for path in [
            "images/2026-10-10-0931-whiteboard.jpg",
            "images/receipt.PNG",
            "images/a b.webp",
            "images/nested/cover.gif",
        ] {
            assert!(is_syncable_image_path(path, "images"), "{path}");
            assert!(!is_syncable_path(path), "{path} is not text");
        }
        for path in [
            "photo.png",
            "daily/photo.png",
            "images.png",
            "imagesx/photo.png",
            "images/note.md",
            "images/scan.pdf",
            "images/.png",
            "images/../photo.png",
            "/images/photo.png",
        ] {
            assert!(!is_syncable_image_path(path, "images"), "{path}");
        }
        assert!(is_syncable_image_path("pictures/a.png", "pictures"));
        assert!(!is_syncable_image_path("images/a.png", "pictures"));
        assert!(!is_syncable_image_path("images/a.png", ""));
    }

    #[test]
    fn every_file_travels_but_the_apps_own() {
        for path in [
            "daily/2026-10-02.md",
            "scan.pdf",
            "video/holiday.mov",
            "no-extension",
            ".thock/config.toml",
            ".thock/synced.md",
            ".gitignore",
            "notes/cafe\u{301}.md",
            ".tmpfiles",
            "notes/git/x.md",
            "a.git.md",
            "projects/site.git/x.md",
            "projects/site/.gitignore",
            ".thock/routines/caf\u{e9}/skills/\u{17f}.md",
            "\u{17f}ync/x.md",
        ] {
            assert!(travels(path), "{path}");
        }
        let long_name = "a".repeat(256);
        for path in [
            "",
            "/etc/passwd",
            "notes/",
            "a//b.md",
            "../b.md",
            "notes/../../b.md",
            "a\\b.md",
            "a\n.md",
            ".thock/sync",
            ".thock/sync/state.json",
            ".Thock/Sync/state.json",
            ".thock/history/HEAD",
            ".thock/cache/x",
            ".git/config",
            ".git",
            ".GIT/config",
            "projects/site/.git/hooks/x",
            "projects/site/.Git/config",
            "projects/site/.git",
            "notes/.tmp0123456789abcdef",
            ".thock/\u{17f}ync/x",
            ".thock/hi\u{17f}tory/x",
            ".thock/hi\u{fb06}ory/x",
            ".Thock/\u{17f}ync",
            ".thoc\u{212a}/sync/x",
            ".thock/sy\u{200c}nc/x",
            ".th\u{200c}ock/sync/x",
            ".th\u{200c}ock/config.toml",
            "projects/.g\u{200c}it/hooks/x",
            long_name.as_str(),
        ] {
            assert!(!travels(path), "{path}");
        }
    }

    #[test]
    fn the_agents_servers_state_is_written_by_the_owner_only() {
        for path in [
            ".thock/state/bridge/clients.toml",
            ".Thock/State/bridge/pending.toml",
            ".thock/state/Bridge",
            ".thock/state/brid\u{200c}ge/clients.toml",
        ] {
            assert!(only_the_owner_writes(path), "{path}");
        }
        for path in [
            ".thock/state/bridges.toml",
            ".thock/state/health.toml",
            ".thock/routines/agents/bridge.toml",
            "state/bridge/clients.toml",
            "daily/2026-10-02.md",
        ] {
            assert!(!only_the_owner_writes(path), "{path}");
        }
    }

    #[test]
    fn syncable_paths() {
        for path in [
            "daily/2026-10-02.md",
            "backlog.md",
            ".thock/config.toml",
            "routines/inbox/routine.toml",
            "reference/clips/A Title.MD",
            "data.csv",
            "notes/caf\u{e9}.md",
        ] {
            assert!(is_syncable_path(path), "{path}");
        }
    }

    #[test]
    fn unsyncable_paths() {
        let long = format!("{}.md", "a".repeat(MAX_PATH_BYTES));
        for path in [
            "",
            "/daily/x.md",
            "daily/x.md/",
            "daily//x.md",
            "./x.md",
            "../x.md",
            "daily/../x.md",
            "image.png",
            "notes/.md",
            "noext",
            ".thock/history/HEAD",
            ".thock/cache/index.json",
            ".thock/sync/state.json",
            ".git/config",
            "a\\b.md",
            "bad\u{7}.md",
            "notes/cafe\u{301}.md",
            long.as_str(),
        ] {
            assert!(!is_syncable_path(path), "{path}");
        }
    }
}
