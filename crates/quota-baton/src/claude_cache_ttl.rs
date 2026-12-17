//! R5 (decision D40 in `docs/decisions.md`): the claude-qb
//! launcher asks Claude Code for a one-hour main-conversation prompt cache only
//! when the dedicated wiring decided `1h` and no user choice is visible before
//! launch. QB writes no settings file; it only sets or removes two variables in
//! the Claude Code child environment. Sub-agent lifetimes are never touched.
use serde::{Deserialize, Serialize};
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

pub(crate) const TTL_VAR: &str = "CLAUDE_CODE_PROMPT_CACHE_TTL";
pub(crate) const FORCE_5M_VAR: &str = "FORCE_PROMPT_CACHING_5M";
pub(crate) const ENABLE_1H_VAR: &str = "ENABLE_PROMPT_CACHING_1H";
pub(crate) const MARKER_VAR: &str = "QB_PROMPT_CACHE_TTL_SOURCE";
const MARKER_VALUE: &str = "launcher";
const SETTINGS_LIMIT: u64 = 1024 * 1024;

/// The persisted decision in the dedicated wiring manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum MainCacheTtl {
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "default")]
    Default,
}

impl std::str::FromStr for MainCacheTtl {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> anyhow::Result<Self> {
        match value {
            "1h" => Ok(Self::OneHour),
            "default" => Ok(Self::Default),
            _ => anyhow::bail!("--claude-main-cache-ttl는 1h 또는 default만 받습니다"),
        }
    }
}

/// Report text for a decision; `None` is a pre-R5 install.
pub(crate) fn decision_label(decision: Option<MainCacheTtl>) -> &'static str {
    match decision {
        Some(MainCacheTtl::OneHour) => "1h",
        Some(MainCacheTtl::Default) => "default",
        None => "없음(R5 이전 설치, default와 같음)",
    }
}

/// What the launcher learns from the wiring manifest at launch time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wiring {
    Decided(Option<MainCacheTtl>),
    /// No dedicated Claude wiring, an unreadable journal, an unfinished or
    /// retained install, or a `--settings` path other than the recorded one.
    Unavailable(&'static str),
}

/// One settings file, judged without interpreting values beyond presence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileState {
    Absent,
    NoChoice,
    Choice,
    Unreadable,
}

/// TTL variables entering the launcher. Values other than `5m`/`1h` are never shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EnvTtl {
    pub force_5m: bool,
    pub ttl: Option<OsString>,
    pub enable_1h: bool,
    pub marker: Option<OsString>,
}

impl EnvTtl {
    pub(crate) fn read(var: &dyn Fn(&str) -> Option<OsString>) -> Self {
        Self {
            force_5m: var(FORCE_5M_VAR).is_some(),
            ttl: var(TTL_VAR),
            enable_1h: var(ENABLE_1H_VAR).is_some(),
            marker: var(MARKER_VAR),
        }
    }
    fn marked(&self) -> bool {
        self.marker.as_deref() == Some(OsStr::new(MARKER_VALUE))
    }
    /// A marked `1h` was set by an outer claude-qb launcher, not by the user.
    fn inherited_from_launcher(&self) -> bool {
        self.marked() && self.ttl.as_deref() == Some(OsStr::new("1h"))
    }
    fn choice(&self) -> bool {
        self.force_5m || self.enable_1h || (self.ttl.is_some() && !self.inherited_from_launcher())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Observed {
    pub wiring: Wiring,
    pub env: EnvTtl,
    pub user: FileState,
    /// `settings.json` and `settings.local.json` of the working folder.
    pub project: [FileState; 2],
    pub managed: bool,
    pub dedicated: FileState,
    /// The user passed `--settings` or `--setting-sources` to claude-qb.
    pub arguments: bool,
}

/// Why the launcher does or does not inject. Only source kinds, never values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    Inject,
    Decision(Option<MainCacheTtl>),
    Unavailable(&'static str),
    Environment,
    Arguments,
    UserSettings,
    ProjectSettings,
    DedicatedSettings,
    ManagedSettings,
    Unreadable(&'static str),
}

impl Reason {
    pub(crate) fn text(self) -> String {
        match self {
            Self::Inject => "넣음 · 주 대화 1h, 하위 에이전트는 기본값".into(),
            Self::Decision(decision) => {
                format!("넣지 않음 · 결정이 {}", decision_label(decision))
            }
            Self::Unavailable(why) => format!("넣지 않음 · {why}"),
            Self::Environment => "넣지 않음 · 사용자 선택: 환경 변수".into(),
            Self::Arguments => "넣지 않음 · 사용자 선택: 실행 인자의 설정".into(),
            Self::UserSettings => "넣지 않음 · 사용자 선택: 사용자 설정".into(),
            Self::ProjectSettings => "넣지 않음 · 사용자 선택: 프로젝트 설정".into(),
            Self::DedicatedSettings => "넣지 않음 · 사용자 선택: 전용 설정 손편집".into(),
            Self::ManagedSettings => "넣지 않음 · 관리 설정이 있음".into(),
            Self::Unreadable(which) => format!("넣지 않음 · {which}을 읽지 못함"),
        }
    }
}

/// Child environment operations. The launcher's own environment never changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildEnv {
    /// Set `TTL=1h` and the marker.
    Inject,
    /// Remove an inherited marked `1h` together with its marker.
    RemoveInherited,
    /// Remove a stray marker; any TTL value is the user's and stays.
    RemoveMarker,
    Keep,
}

impl ChildEnv {
    pub(crate) fn set(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Inject => &[(TTL_VAR, "1h"), (MARKER_VAR, MARKER_VALUE)],
            _ => &[],
        }
    }
    pub(crate) fn remove(self) -> &'static [&'static str] {
        match self {
            Self::RemoveInherited => &[TTL_VAR, MARKER_VAR],
            Self::RemoveMarker => &[MARKER_VAR],
            _ => &[],
        }
    }
}

/// Appendix B.1 "launcher child environment" rules, as a pure function.
pub(crate) fn decide(observed: &Observed) -> (Reason, ChildEnv) {
    let choice = if observed.env.choice() {
        Some(Reason::Environment)
    } else if observed.arguments {
        Some(Reason::Arguments)
    } else if observed.user == FileState::Choice {
        Some(Reason::UserSettings)
    } else if observed.project.contains(&FileState::Choice) {
        Some(Reason::ProjectSettings)
    } else if observed.dedicated == FileState::Choice {
        Some(Reason::DedicatedSettings)
    } else if observed.managed {
        Some(Reason::ManagedSettings)
    } else {
        None
    };
    let unreadable = if observed.user == FileState::Unreadable {
        Some(Reason::Unreadable("사용자 설정"))
    } else if observed.project.contains(&FileState::Unreadable) {
        Some(Reason::Unreadable("프로젝트 설정"))
    } else if observed.dedicated == FileState::Unreadable {
        Some(Reason::Unreadable("전용 설정"))
    } else {
        None
    };
    let reason = match observed.wiring {
        Wiring::Unavailable(why) => Reason::Unavailable(why),
        Wiring::Decided(decision @ (None | Some(MainCacheTtl::Default))) => {
            Reason::Decision(decision)
        }
        Wiring::Decided(Some(MainCacheTtl::OneHour)) => {
            choice.or(unreadable).unwrap_or(Reason::Inject)
        }
    };
    let child = if reason == Reason::Inject {
        ChildEnv::Inject
    } else if observed.env.inherited_from_launcher() {
        ChildEnv::RemoveInherited
    } else if observed.env.marker.is_some() {
        ChildEnv::RemoveMarker
    } else {
        ChildEnv::Keep
    };
    (reason, child)
}

/// Settings file judgment: a top-level `promptCacheTtl`, or one of the three TTL
/// variables in its `env` block, is a choice. Missing is no choice; anything
/// unreadable or not a JSON object cannot be judged.
pub(crate) fn settings_file(path: &Path) -> FileState {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return FileState::Absent,
        Err(_) => return FileState::Unreadable,
    };
    let mut bytes = Vec::new();
    if file
        .take(SETTINGS_LIMIT + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > SETTINGS_LIMIT
    {
        return FileState::Unreadable;
    }
    let Ok(serde_json::Value::Object(object)) = serde_json::from_slice(&bytes) else {
        return FileState::Unreadable;
    };
    if object.contains_key("promptCacheTtl") {
        return FileState::Choice;
    }
    match object.get("env") {
        None => FileState::NoChoice,
        Some(serde_json::Value::Object(env)) => {
            if [TTL_VAR, FORCE_5M_VAR, ENABLE_1H_VAR]
                .iter()
                .any(|name| env.contains_key(*name))
            {
                FileState::Choice
            } else {
                FileState::NoChoice
            }
        }
        Some(_) => FileState::Unreadable,
    }
}

/// `--settings` or `--setting-sources` passed by the user, in any form.
pub(crate) fn arguments_choose(args: &[OsString]) -> bool {
    args.iter().any(|arg| {
        arg.to_str().is_some_and(|arg| {
            ["--settings", "--setting-sources"]
                .iter()
                .any(|name| arg == *name || arg.starts_with(&format!("{name}=")))
        })
    })
}

/// Where the launcher looks. Tests inject every path and the registry probe.
pub(crate) struct Sources {
    pub user_dir: PathBuf,
    /// `%USERPROFILE%\.claude`, checked for `remote-settings.json` too when the
    /// user directory was moved with `CLAUDE_CONFIG_DIR`.
    pub profile_dir: Option<PathBuf>,
    pub working_dir: PathBuf,
    pub managed_dirs: Vec<PathBuf>,
}

impl Sources {
    pub(crate) fn from_environment(var: &dyn Fn(&str) -> Option<OsString>) -> Option<Self> {
        let profile = var("USERPROFILE").map(|p| PathBuf::from(p).join(".claude"));
        let user_dir = var("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| profile.clone())?;
        Some(Self {
            user_dir,
            profile_dir: profile,
            working_dir: std::env::current_dir().ok()?,
            managed_dirs: managed_dirs(var),
        })
    }

    /// Any managed source present, regardless of content.
    pub(crate) fn managed(&self, registry: &dyn Fn() -> bool) -> bool {
        let file = self.managed_dirs.iter().any(|dir| {
            dir.join("managed-settings.json").exists()
                || std::fs::read_dir(dir.join("managed-settings.d"))
                    .is_ok_and(|mut entries| entries.next().is_some())
        });
        let remote = std::iter::once(&self.user_dir)
            .chain(self.profile_dir.as_ref())
            .any(|dir| dir.join("remote-settings.json").exists());
        file || remote || registry()
    }

    pub(crate) fn observe(
        &self,
        wiring: Wiring,
        env: EnvTtl,
        dedicated: Option<&Path>,
        args: &[OsString],
        registry: &dyn Fn() -> bool,
    ) -> Observed {
        let project = self.working_dir.join(".claude");
        Observed {
            wiring,
            env,
            user: settings_file(&self.user_dir.join("settings.json")),
            project: [
                settings_file(&project.join("settings.json")),
                settings_file(&project.join("settings.local.json")),
            ],
            managed: self.managed(registry),
            dedicated: dedicated.map_or(FileState::Absent, settings_file),
            arguments: arguments_choose(args),
        }
    }
}

fn managed_dirs(var: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from(r"C:\Program Files\ClaudeCode")];
    for name in ["ProgramW6432", "ProgramFiles"] {
        if let Some(dir) = var(name).map(|p| PathBuf::from(p).join("ClaudeCode"))
            && !dirs.contains(&dir)
        {
            dirs.push(dir);
        }
    }
    dirs
}

fn process_var(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

fn judge(
    sources: Option<Sources>,
    wiring: Wiring,
    dedicated: Option<&Path>,
    args: &[OsString],
) -> (Reason, ChildEnv) {
    let env = EnvTtl::read(&process_var);
    let observed = match sources {
        Some(sources) => sources.observe(wiring, env, dedicated, args, &registry_policy_present),
        // Without a user folder or working folder nothing can be judged.
        None => Observed {
            wiring,
            env,
            user: FileState::Unreadable,
            project: [FileState::Unreadable; 2],
            managed: false,
            dedicated: FileState::Absent,
            arguments: arguments_choose(args),
        },
    };
    decide(&observed)
}

fn user_profile() -> Option<PathBuf> {
    process_var("USERPROFILE")
        .or_else(|| process_var("HOME"))
        .map(PathBuf::from)
}

/// The launch path: wiring journal, process environment, files, registry.
pub(crate) fn at_launch(settings: Option<&Path>, args: &[OsString]) -> (Reason, ChildEnv) {
    let wiring = match qb_core::home() {
        Ok(home) => crate::platform::cutover::launch_cache_ttl(&home, settings),
        Err(_) => Wiring::Unavailable("배선 기록을 읽지 못함"),
    };
    judge(
        Sources::from_environment(&process_var),
        wiring,
        settings,
        args,
    )
}

/// Preview and `doctor`: what a claude-qb launch in the current folder would do
/// with `wiring`, given the dedicated settings path the launcher passes.
pub(crate) fn current_folder(wiring: Wiring, user: &Path) -> Reason {
    let dedicated = user.join(".claude-qb").join("settings.json");
    let profile = user.join(".claude");
    let sources = std::env::current_dir().ok().map(|working_dir| Sources {
        user_dir: process_var("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| profile.clone()),
        profile_dir: Some(profile),
        working_dir,
        managed_dirs: managed_dirs(&process_var),
    });
    judge(sources, wiring, Some(&dedicated), &[]).0
}

/// One `doctor` line: the saved decision and the current-folder judgment.
pub(crate) fn doctor_line(qb_home: &Path) -> String {
    let Some(user) = user_profile() else {
        return "claude-qb 주 대화 캐시 수명: 사용자 홈을 찾지 못함".into();
    };
    let settings = user.join(".claude-qb").join("settings.json");
    let wiring = crate::platform::cutover::launch_cache_ttl(qb_home, Some(&settings));
    let decision = match wiring {
        Wiring::Decided(decision) => decision_label(decision).to_string(),
        Wiring::Unavailable(why) => why.to_string(),
    };
    format!(
        "claude-qb 주 대화 캐시 수명: 결정 {decision} · 현재 폴더에서 {}",
        current_folder(wiring, &user).text()
    )
}

/// Claude Code's managed-settings policy key under `HKLM` and `HKCU`.
pub(crate) const POLICY_KEY: &str = r"SOFTWARE\Policies\ClaudeCode";
/// The policy value that carries the managed settings.
pub(crate) const POLICY_VALUE: &str = "Settings";

/// `Settings` value under `HKLM` or `HKCU` `SOFTWARE\Policies\ClaudeCode`. Any
/// error other than "not found" counts as present, so the launcher stays out.
pub(crate) fn registry_policy_present() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    policy_present_under(&[HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER])
}

/// The registry reader with its roots as a parameter, so a test can point it
/// at a throwaway key. The key path and value name are the production constants.
fn policy_present_under(roots: &[windows::Win32::System::Registry::HKEY]) -> bool {
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA},
            System::Registry::{
                HKEY, KEY_QUERY_VALUE, KEY_WOW64_64KEY, RegCloseKey, RegOpenKeyExW,
                RegQueryValueExW,
            },
        },
        core::PCWSTR,
    };
    let key_name: Vec<u16> = POLICY_KEY.encode_utf16().chain(Some(0)).collect();
    let value_name: Vec<u16> = POLICY_VALUE.encode_utf16().chain(Some(0)).collect();
    roots.iter().any(|&root| {
        let mut key = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR(key_name.as_ptr()),
                None,
                KEY_QUERY_VALUE | KEY_WOW64_64KEY,
                &mut key,
            )
        };
        if opened == ERROR_FILE_NOT_FOUND {
            return false;
        }
        if !opened.is_ok() {
            return true;
        }
        let queried =
            unsafe { RegQueryValueExW(key, PCWSTR(value_name.as_ptr()), None, None, None, None) };
        unsafe {
            let _ = RegCloseKey(key);
        }
        queried.is_ok() || queried == ERROR_MORE_DATA || queried != ERROR_FILE_NOT_FOUND
    })
}

#[cfg(test)]
#[path = "claude_cache_ttl_tests.rs"]
mod tests;

/// Kept in this Windows module root: the test drives the real registry API.
#[cfg(test)]
mod registry_tests {
    use super::{POLICY_KEY, POLICY_VALUE, policy_present_under};

    /// R3: the real registry reader against a throwaway `HKCU` key. The production
    /// roots are `HKLM` and `HKCU`; this test passes its own root and never writes
    /// under either policy key.
    #[test]
    fn registry_reader_finds_the_policy_value_under_a_throwaway_root() {
        use windows::{
            Win32::System::Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_OPTION_VOLATILE, REG_SZ, RegCloseKey,
                RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegSetValueExW,
            },
            core::PCWSTR,
        };
        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain(Some(0)).collect()
        }
        fn create(root: HKEY, path: &str) -> HKEY {
            let path = wide(path);
            let mut key = HKEY::default();
            let created = unsafe {
                RegCreateKeyExW(
                    root,
                    PCWSTR(path.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_VOLATILE,
                    KEY_ALL_ACCESS,
                    None,
                    &mut key,
                    None,
                )
            };
            assert!(created.is_ok(), "create test key");
            key
        }
        /// Closes the throwaway root and deletes its whole tree, also on failure.
        struct Throwaway(HKEY, Vec<u16>);
        impl Drop for Throwaway {
            fn drop(&mut self) {
                unsafe {
                    let _ = RegCloseKey(self.0);
                    let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(self.1.as_ptr()));
                    // Fails while another run still has its own key under it.
                    let parent = wide(r"Software\quota-baton-test");
                    let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(parent.as_ptr()));
                }
            }
        }

        assert_eq!(POLICY_KEY, r"SOFTWARE\Policies\ClaudeCode");
        assert_eq!(POLICY_VALUE, "Settings");
        let path = format!(
            r"Software\quota-baton-test\r3-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let root = Throwaway(create(HKEY_CURRENT_USER, &path), wide(&path));

        assert!(!policy_present_under(&[root.0]), "no policy key");
        let policy = create(root.0, POLICY_KEY);
        assert!(!policy_present_under(&[root.0]), "key without the value");
        let other = wide("Other");
        let bytes: Vec<u8> = wide("{}").into_iter().flat_map(u16::to_le_bytes).collect();
        unsafe {
            assert!(
                RegSetValueExW(policy, PCWSTR(other.as_ptr()), None, REG_SZ, Some(&bytes)).is_ok()
            );
        }
        assert!(!policy_present_under(&[root.0]), "another value only");
        let name = wide(POLICY_VALUE);
        unsafe {
            assert!(
                RegSetValueExW(policy, PCWSTR(name.as_ptr()), None, REG_SZ, Some(&bytes)).is_ok()
            );
            let _ = RegCloseKey(policy);
        }
        assert!(policy_present_under(&[root.0]), "policy value present");
        drop(root);
        let gone = wide(&path);
        let mut reopened = HKEY::default();
        let opened = unsafe {
            windows::Win32::System::Registry::RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(gone.as_ptr()),
                None,
                windows::Win32::System::Registry::KEY_QUERY_VALUE,
                &mut reopened,
            )
        };
        assert_eq!(
            opened,
            windows::Win32::Foundation::ERROR_FILE_NOT_FOUND,
            "throwaway key removed"
        );
    }
}
