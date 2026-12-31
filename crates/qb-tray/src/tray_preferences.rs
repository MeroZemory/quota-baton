//! Worker-only, per-home tray preferences and notice memory. No account data is
//! persisted here: notice memory holds only provider names, opaque digests and
//! observation and reset times.
use crate::notices::{ExhaustedMemory, ReloginMemory};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Preferences {
    pub(crate) excluded_expanded: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema: u8,
    excluded_expanded: bool,
}

fn directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Bounded read of a regular file directly under `<home>/state`. Missing,
/// linked, oversized or unreadable files read as absent.
fn read_state_file(home: &Path, name: &str, limit: usize) -> Option<Vec<u8>> {
    let state = home.join("state");
    if !directory(home) || !directory(&state) {
        return None;
    }
    let path = state.join(name);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

pub(crate) fn load(home: &Path) -> Preferences {
    let read = || -> Option<Preferences> {
        let bytes = read_state_file(home, "tray-ui.json", 4096)?;
        let file: File = serde_json::from_slice(&bytes).ok()?;
        (file.schema == 1).then_some(Preferences {
            excluded_expanded: file.excluded_expanded,
        })
    };
    read().unwrap_or_default()
}

pub(crate) fn save(home: &Path, preferences: Preferences) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    save_with_counter(home, preferences, &NEXT)
}

fn save_with_counter(
    home: &Path,
    preferences: Preferences,
    next: &AtomicU64,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(&File {
        schema: 1,
        excluded_expanded: preferences.excluded_expanded,
    })?;
    write_state_file(home, "tray-ui.json", "tray-ui", &bytes, next)
}

/// Atomic replace of `<home>/state/<name>` through a fresh temporary file.
fn write_state_file(
    home: &Path,
    name: &str,
    temporary_prefix: &str,
    bytes: &[u8],
    next: &AtomicU64,
) -> std::io::Result<()> {
    if !directory(home) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let state = home.join("state");
    match fs::create_dir(&state) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    if !directory(&state) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let path = state.join(name);
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut created = None;
    for _ in 0..8 {
        let path = state.join(format!(
            ".{temporary_prefix}-{}-{}.tmp",
            std::process::id(),
            next.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => {
                created = Some((path, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let (temporary, mut file) = created.ok_or(std::io::ErrorKind::AlreadyExists)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

// 구버전은 알 수 없는 필드가 있으면 한도 알림 파일 전체를 버린다. 별도 파일을 쓴다.
const RELOGIN_FILE: &str = "tray-relogin-v1.json";

fn valid_relogin(memory: &ReloginMemory) -> bool {
    memory.len() <= crate::notices::MAX_ACCOUNT_LIMITS
        && memory
            .keys()
            .all(|key| key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn load_relogin(home: &Path) -> ReloginMemory {
    read_state_file(home, RELOGIN_FILE, 64 * crate::notices::MAX_ACCOUNT_LIMITS)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(valid_relogin)
        .unwrap_or_default()
}

pub(crate) fn save_relogin(home: &Path, memory: &ReloginMemory) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if !valid_relogin(memory) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    write_state_file(
        home,
        RELOGIN_FILE,
        "tray-relogin",
        &serde_json::to_vec(memory)?,
        &NEXT,
    )
}

const NOTICE_MEMORY: &str = "tray-notices.json";

/// Last announced limit states for providers and accounts, as
/// opaque digests. Kept separate from `tray-ui.json` so either file can be
/// lost or rejected without affecting the other.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoticeFile {
    schema: u8,
    exhausted: BTreeMap<String, String>,
    // Added after the first schema-1 files; older files simply have no reset times.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    exhausted_reset: BTreeMap<String, i64>,
    // Pool `eligible` when announced; files without it end the state on any `eligible > 0`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    exhausted_eligible: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    account_limits: BTreeMap<String, crate::notices::LimitPeriod>,
}

fn valid_notice_memory(memory: &ExhaustedMemory) -> bool {
    memory.accounts.len() <= crate::notices::MAX_ACCOUNT_LIMITS
        && memory
            .accounts
            .keys()
            .all(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
        && memory.digests.iter().all(|(provider, digest)| {
            matches!(provider.as_str(), "claude" | "codex")
                && digest.len() == 32
                && digest
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
        && memory
            .resets
            .keys()
            .chain(memory.eligibles.keys())
            .all(|provider| memory.digests.contains_key(provider))
}

/// A missing, corrupt or unknown file is empty memory.
pub(crate) fn load_notice_memory(home: &Path) -> ExhaustedMemory {
    read_state_file(
        home,
        NOTICE_MEMORY,
        4096 + 160 * crate::notices::MAX_ACCOUNT_LIMITS,
    )
    .and_then(|bytes| serde_json::from_slice::<NoticeFile>(&bytes).ok())
    .filter(|file| file.schema == 1)
    .map(|file| ExhaustedMemory {
        digests: file.exhausted,
        resets: file.exhausted_reset,
        eligibles: file.exhausted_eligible,
        accounts: file.account_limits,
    })
    .filter(valid_notice_memory)
    .unwrap_or_default()
}

pub(crate) fn save_notice_memory(home: &Path, memory: ExhaustedMemory) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if !valid_notice_memory(&memory) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let bytes = serde_json::to_vec(&NoticeFile {
        schema: 1,
        exhausted: memory.digests,
        exhausted_reset: memory.resets,
        exhausted_eligible: memory.eligibles,
        account_limits: memory.accounts,
    })?;
    write_state_file(home, NOTICE_MEMORY, "tray-notices", &bytes, &NEXT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r19_disclosure_survives_restart_and_is_separate_per_home() -> anyhow::Result<()> {
        let one = tempfile::tempdir()?;
        let two = tempfile::tempdir()?;
        assert!(!load(one.path()).excluded_expanded);
        save(
            one.path(),
            Preferences {
                excluded_expanded: true,
            },
        )?;
        assert!(load(one.path()).excluded_expanded);
        assert!(!load(two.path()).excluded_expanded);
        save(one.path(), Preferences::default())?;
        assert!(!load(one.path()).excluded_expanded);
        assert_eq!(fs::read_dir(one.path().join("state"))?.count(), 1);
        Ok(())
    }

    #[test]
    fn r19_unknown_or_broken_preferences_collapse_without_overwriting() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        fs::create_dir(home.path().join("state"))?;
        let path = home.path().join("state/tray-ui.json");
        for bytes in [
            br#"{"schema":2,"excluded_expanded":true}"#.as_slice(),
            br#"{"schema":1,"excluded_expanded":true,"account":"unexpected"}"#,
            b"{",
        ] {
            fs::write(&path, bytes)?;
            assert!(!load(home.path()).excluded_expanded);
            assert_eq!(fs::read(&path)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn relogin_file_is_bounded_private_and_independent_of_quota_alerts() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let home = home.path();
        let mut limits = ExhaustedMemory::default();
        limits.digests.insert("codex".into(), "c".repeat(32));
        save_notice_memory(home, limits.clone())?;
        let path = home.join("state").join(RELOGIN_FILE);
        assert!(load_relogin(home).is_empty());
        let memory = ReloginMemory::from([("a".repeat(32), None), ("f".repeat(32), Some(123))]);
        save_relogin(home, &memory)?;
        assert_eq!(load_relogin(home), memory);
        assert!(save_relogin(home, &ReloginMemory::from([("not-an-id".into(), None)])).is_err());
        assert_eq!(load_relogin(home), memory);
        for invalid in ["{", r#"{"not-an-id":0}"#] {
            fs::write(&path, invalid)?;
            assert!(load_relogin(home).is_empty());
            assert_eq!(load_notice_memory(home), limits);
        }
        save_relogin(home, &ReloginMemory::new())?;
        assert!(load_relogin(home).is_empty());
        assert_eq!(load_notice_memory(home), limits);
        Ok(())
    }

    #[test]
    fn notice_memory_survives_restart_and_broken_files_read_as_empty() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        assert_eq!(load_notice_memory(home.path()), ExhaustedMemory::default());
        let mut memory = ExhaustedMemory {
            digests: BTreeMap::from([(
                "codex".to_owned(),
                "0123456789abcdef0123456789abcdef".to_owned(),
            )]),
            resets: BTreeMap::new(),
            eligibles: BTreeMap::new(),
            accounts: BTreeMap::new(),
        };
        save_notice_memory(home.path(), memory.clone())?;
        assert_eq!(load_notice_memory(home.path()), memory);
        memory.resets.insert("codex".to_owned(), 4_070_908_800);
        save_notice_memory(home.path(), memory.clone())?;
        assert_eq!(load_notice_memory(home.path()), memory);
        memory.eligibles.insert("codex".to_owned(), 1);
        save_notice_memory(home.path(), memory.clone())?;
        assert_eq!(load_notice_memory(home.path()), memory);
        // The preferences file is independent.
        assert!(!load(home.path()).excluded_expanded);
        let path = home.path().join("state/tray-notices.json");
        for bytes in [
            b"{".as_slice(),
            br#"{"schema":2,"exhausted":{}}"#,
            br#"{"schema":1,"exhausted":{"codex":"cx-account-id"}}"#,
            br#"{"schema":1,"exhausted":{"other":"0123456789abcdef0123456789abcdef"}}"#,
            br#"{"schema":1,"exhausted":{},"account":"unexpected"}"#,
            br#"{"schema":1,"exhausted":{},"exhausted_reset":{"codex":1}}"#,
            br#"{"schema":1,"exhausted":{},"exhausted_eligible":{"codex":1}}"#,
            br#"{"schema":1,"exhausted":{"codex":"0123456789abcdef0123456789abcdef"},"exhausted_eligible":{"codex":-1}}"#,
            br#"{"schema":1,"exhausted":{"codex":"0123456789abcdef0123456789abcdef"},"exhausted_reset":{"codex":"soon"}}"#,
        ] {
            fs::write(&path, bytes)?;
            assert_eq!(load_notice_memory(home.path()), ExhaustedMemory::default());
        }
        // An older schema-1 file without reset times still loads.
        fs::write(
            &path,
            br#"{"schema":1,"exhausted":{"codex":"0123456789abcdef0123456789abcdef"}}"#,
        )?;
        assert_eq!(load_notice_memory(home.path()).digests.len(), 1);
        // Account data is never written.
        assert!(
            save_notice_memory(
                home.path(),
                ExhaustedMemory {
                    digests: BTreeMap::from([("codex".to_owned(), "cx-account-id".to_owned())]),
                    resets: BTreeMap::new(),
                    eligibles: BTreeMap::new(),
                    accounts: BTreeMap::new(),
                }
            )
            .is_err()
        );
        save_notice_memory(home.path(), ExhaustedMemory::default())?;
        assert_eq!(load_notice_memory(home.path()), ExhaustedMemory::default());
        assert_eq!(fs::read_dir(home.path().join("state"))?.count(), 1);
        Ok(())
    }

    #[test]
    fn r19_leftover_temporary_file_is_preserved_and_does_not_lose_the_choice() -> anyhow::Result<()>
    {
        let home = tempfile::tempdir()?;
        let state = home.path().join("state");
        fs::create_dir(&state)?;
        let leftover = state.join(format!(".tray-ui-{}-0.tmp", std::process::id()));
        fs::write(&leftover, b"earlier interrupted write")?;
        save_with_counter(
            home.path(),
            Preferences {
                excluded_expanded: true,
            },
            &AtomicU64::new(0),
        )?;
        assert!(load(home.path()).excluded_expanded);
        assert_eq!(fs::read(&leftover)?, b"earlier interrupted write");
        assert_eq!(fs::read_dir(state)?.count(), 2);
        Ok(())
    }
}
